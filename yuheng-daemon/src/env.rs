//! 环境与混合工况（env）：产品定位画像 + 风 / 雨 / 浸水 / 热 / 振动叠加求解。
//!
//! 和 lab / fea 的分工：
//! - `lab`：工况定强下的刚体运动（过载、触地力）；
//! - `fea`：单一惯性载荷下的连续体应力 / 模态 / 稳态热；
//! - `env`：把「这个产品会被丢在什么环境里」写成画像（profile），
//!   再把风、雨、浸水、温度、振动折成等效载荷叠加，一次求解给出结论。
//!
//! ```text
//! deliverables/<name>/lab/env.json      本资产选用的画像与覆盖参数（可改）
//! deliverables/<name>/lab/mix.json      混合条件结果：summary + criteria + series
//! deliverables/<name>/lab/evidence.json 证据链汇总：spec / fea / rework / mix
//! ```
//!
//! 口径：线弹性叠加（位移按方向解一次再线性组合），气动/水动力用工程阻力公式，
//! 温度用「体热源 + 表面对流」的稳态传导解，振动用共振放大后的伪静载。
//! 所有公式在输出的 `limits` 里写清楚，便于评审复核。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::{fea, lab};

/// 求解器标识。
pub const SOLVER: &str = "yuheng.env/1";
/// 资产级画像覆盖文件的相对路径（相对资产目录）。
pub const PROFILE_SUB: &str = "lab/env.json";

const G0: f64 = 9.80665;
const RHO_W: f64 = 1025.0;

/* ------------------------------ 产品定位画像 ------------------------------ */

/// 产品画像：同一套物理，不同定位只在「环境参数 + 判据阈值」上分开。
///
/// 这些数是按产品类别的常见使用上限取的（不是平均值）：
/// 跌落高度取该品类用户实际会遇到的最高投放高度，风速取该品类允许作业的上限，
/// 温度取使用温度上限，振动取该安装方式的量级。
pub struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    pub positioning: &'static str,
    pub note: &'static str,
    /// 跌落/投放高度 m
    pub drop_h: f64,
    /// 作业风速上限 m/s
    pub wind_ms: f64,
    /// 阵风系数（峰值/平均）
    pub gust: f64,
    /// 降雨强度 mm/h
    pub rain_mm_h: f64,
    /// 环境温度 ℃
    pub ambient_c: f64,
    /// 使用海拔 m
    pub altitude_m: f64,
    /// 浸没深度 m（0 = 不入水）
    pub submerge_m: f64,
    /// 水流速度 m/s
    pub current_ms: f64,
    /// 振动量级 g（rms）
    pub vib_g: f64,
    /// 振动主频 Hz
    pub vib_hz: f64,
    /// 每小时等效循环数（疲劳统计）
    pub cycles_per_h: f64,
    /// 整机功耗 W
    pub power_w: f64,
    /// 迎风/迎流阻力系数
    pub cd: f64,
    /// 安全系数判据
    pub safety: f64,
    /// 振动放大后允许的最大加速度 g
    pub vib_limit_g: f64,
    /// 最高允许温度 ℃
    pub temp_limit_c: f64,
}

pub const PROFILES: &[Profile] = &[
    Profile {
        id: "micro-drone",
        name: "消费级航拍 / 巡检无人机",
        positioning: "≤1.5 kg 多旋翼，人可手持起降",
        note: "跌落按手持高度 1.0 m；风速取 5 级上限；雨天允许短时作业；电池仓温度是主要约束",
        drop_h: 1.0,
        wind_ms: 10.8,
        gust: 1.5,
        rain_mm_h: 5.0,
        ambient_c: 35.0,
        altitude_m: 500.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 1.5,
        vib_hz: 45.0,
        cycles_per_h: 7200.0,
        power_w: 15.0,
        cd: 1.1,
        safety: 1.6,
        vib_limit_g: 3.0,
        temp_limit_c: 65.0,
    },
    Profile {
        id: "cargo-drone",
        name: "物流载重无人机",
        positioning: "5–25 kg 载荷，常态化派送",
        note: "载重舱与起落架承力大，跌落取 1.5 m；6 级风仍要能回航；结构疲劳按每天多架次累计",
        drop_h: 1.5,
        wind_ms: 13.9,
        gust: 1.6,
        rain_mm_h: 15.0,
        ambient_c: 45.0,
        altitude_m: 1000.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 2.5,
        vib_hz: 35.0,
        cycles_per_h: 5400.0,
        power_w: 180.0,
        cd: 1.2,
        safety: 1.8,
        vib_limit_g: 4.0,
        temp_limit_c: 75.0,
    },
    Profile {
        id: "handheld",
        name: "手持 / 便携设备",
        positioning: "单手可持，随身携带",
        note: "最常见失效是脱手跌落，取 1.5 m 到硬地；无风载；温升来自自身功耗，握持温感是上限",
        drop_h: 1.5,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 40.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 2.0,
        vib_hz: 30.0,
        cycles_per_h: 1800.0,
        power_w: 6.0,
        cd: 1.0,
        safety: 1.6,
        vib_limit_g: 3.5,
        temp_limit_c: 55.0,
    },
    Profile {
        id: "outdoor-fixed",
        name: "户外固定安装（杆 / 塔 / 屋顶）",
        positioning: "长期固定，靠支架与抱箍承力",
        note: "12 级风仍不能脱开或翻倒；暴雨与暴晒同时出现；结构按常年风振累积疲劳",
        drop_h: 0.0,
        wind_ms: 32.7,
        gust: 1.8,
        rain_mm_h: 50.0,
        ambient_c: 55.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 1.0,
        vib_hz: 15.0,
        cycles_per_h: 900.0,
        power_w: 40.0,
        cd: 1.3,
        safety: 2.0,
        vib_limit_g: 2.0,
        temp_limit_c: 80.0,
    },
    Profile {
        id: "underwater",
        name: "水下 / 浸没设备",
        positioning: "30 m 以浅，密封舱 + 推进器",
        note: "浮力要接近中性但不能失控上浮；水流是主要侧向载荷；水冷让温升不再主导",
        drop_h: 0.0,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 5.0,
        altitude_m: 0.0,
        submerge_m: 30.0,
        current_ms: 1.5,
        vib_g: 0.5,
        vib_hz: 20.0,
        cycles_per_h: 7200.0,
        power_w: 25.0,
        cd: 1.1,
        safety: 2.2,
        vib_limit_g: 1.5,
        temp_limit_c: 45.0,
    },
    Profile {
        id: "vehicle",
        name: "车载 / 运输安装",
        positioning: "随车运输，靠减振支架固定",
        note: "路面冲击是主导载荷；湿度与温度循环来自车厢环境；振动谱覆盖 5–500 Hz",
        drop_h: 0.8,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 45.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 3.0,
        vib_hz: 25.0,
        cycles_per_h: 3600.0,
        power_w: 20.0,
        cd: 1.0,
        safety: 1.8,
        vib_limit_g: 5.0,
        temp_limit_c: 70.0,
    },
    // ---- 以下是非航空品类：同一套求解器，只换环境上限与阈值 ----
    Profile {
        id: "auto-part",
        name: "车载结构件 / 车身附件",
        positioning: "随车长期受力，靠螺栓/支架固定",
        note: "路面冲击与发动机振动是主导载荷；温度按发动机舱取值；无风无雨（车内/舱内）",
        drop_h: 1.0,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 45.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 3.5,
        vib_hz: 20.0,
        cycles_per_h: 3600.0,
        power_w: 0.0,
        cd: 1.0,
        safety: 2.0,
        vib_limit_g: 6.0,
        temp_limit_c: 105.0,
    },
    Profile {
        id: "battery-pack",
        name: "电池包 / 储能模组",
        positioning: "多串并电芯 + 结构箱体，承重与散热并重",
        note: "电芯发热是温升主因；振动与挤压是结构主因；温度上限按电芯安全边界取",
        drop_h: 1.2,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 35.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 2.5,
        vib_hz: 30.0,
        cycles_per_h: 7200.0,
        power_w: 60.0,
        cd: 1.0,
        safety: 2.0,
        vib_limit_g: 4.0,
        temp_limit_c: 55.0,
    },
    Profile {
        id: "power-strip",
        name: "插板 / 排插 / 插座",
        positioning: "桌面或嵌入式，长期通电，靠外壳承力",
        note: "跌落与插拔是结构主因（插拔力属未接入项）；满载铜排与触点温升是热主因",
        drop_h: 1.2,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 40.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 0.5,
        vib_hz: 10.0,
        cycles_per_h: 900.0,
        power_w: 25.0,
        cd: 1.0,
        safety: 1.8,
        vib_limit_g: 2.0,
        temp_limit_c: 70.0,
    },
    Profile {
        id: "enclosure",
        name: "机箱 / 机柜 / 控制盒",
        positioning: "固定安装，内部有热源与风扇",
        note: "内部功耗密度高、靠自然对流或风扇散热；钣金薄壁件对屈曲敏感",
        drop_h: 0.5,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 45.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 1.0,
        vib_hz: 15.0,
        cycles_per_h: 1800.0,
        power_w: 150.0,
        cd: 1.0,
        safety: 1.8,
        vib_limit_g: 3.0,
        temp_limit_c: 70.0,
    },
    Profile {
        id: "robot-arm",
        name: "机械臂 / 云台 / 传动支架",
        positioning: "往复运动，悬臂受力，启停冲击大",
        note: "启停惯性与末端负载是主载荷；振动来自传动啮合；疲劳按往复次数累计",
        drop_h: 0.8,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 45.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 3.0,
        vib_hz: 25.0,
        cycles_per_h: 3600.0,
        power_w: 80.0,
        cd: 1.0,
        safety: 2.0,
        vib_limit_g: 5.0,
        temp_limit_c: 70.0,
    },
    Profile {
        id: "shelf-rack",
        name: "货架 / 承力支架 / 安装梁",
        positioning: "静态承重结构，长期受恒载与偶发冲击",
        note: "恒载与偏载是主载荷；屈曲与连接节点是主失效模式；几乎无热源",
        drop_h: 0.3,
        wind_ms: 0.0,
        gust: 1.0,
        rain_mm_h: 0.0,
        ambient_c: 40.0,
        altitude_m: 0.0,
        submerge_m: 0.0,
        current_ms: 0.0,
        vib_g: 0.5,
        vib_hz: 10.0,
        cycles_per_h: 300.0,
        power_w: 0.0,
        cd: 1.0,
        safety: 2.5,
        vib_limit_g: 2.0,
        temp_limit_c: 55.0,
    },
];

pub fn find_profile(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id || p.name == id)
}

/// 兜底画像：没有资产上下文时用第一个（消费级航拍）。
pub fn default_env() -> Env {
    Env::from_profile(&PROFILES[0])
}

fn profile_json(p: &Profile) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(p.id.into()));
    o.set("name", Json::Str(p.name.into()));
    o.set("positioning", Json::Str(p.positioning.into()));
    o.set("note", Json::Str(p.note.into()));
    o.set("drop_h", Json::Num(p.drop_h));
    o.set("wind_ms", Json::Num(p.wind_ms));
    o.set("gust", Json::Num(p.gust));
    o.set("rain_mm_h", Json::Num(p.rain_mm_h));
    o.set("ambient_c", Json::Num(p.ambient_c));
    o.set("altitude_m", Json::Num(p.altitude_m));
    o.set("submerge_m", Json::Num(p.submerge_m));
    o.set("current_ms", Json::Num(p.current_ms));
    o.set("vib_g", Json::Num(p.vib_g));
    o.set("vib_hz", Json::Num(p.vib_hz));
    o.set("cycles_per_h", Json::Num(p.cycles_per_h));
    o.set("power_w", Json::Num(p.power_w));
    o.set("cd", Json::Num(p.cd));
    o.set("safety", Json::Num(p.safety));
    o.set("vib_limit_g", Json::Num(p.vib_limit_g));
    o.set("temp_limit_c", Json::Num(p.temp_limit_c));
    o
}

/// 解析后的环境参数（画像 + 资产覆盖 + 本次显式参数）。
#[derive(Clone)]
pub struct Env {
    pub id: String,
    pub name: String,
    pub positioning: String,
    pub drop_h: f64,
    pub wind_ms: f64,
    pub gust: f64,
    pub rain_mm_h: f64,
    pub ambient_c: f64,
    pub altitude_m: f64,
    pub submerge_m: f64,
    pub current_ms: f64,
    pub vib_g: f64,
    pub vib_hz: f64,
    pub cycles_per_h: f64,
    pub power_w: f64,
    pub cd: f64,
    pub safety: f64,
    pub vib_limit_g: f64,
    pub temp_limit_c: f64,
}

impl Env {
    fn from_profile(p: &Profile) -> Env {
        Env {
            id: p.id.into(),
            name: p.name.into(),
            positioning: p.positioning.into(),
            drop_h: p.drop_h,
            wind_ms: p.wind_ms,
            gust: p.gust,
            rain_mm_h: p.rain_mm_h,
            ambient_c: p.ambient_c,
            altitude_m: p.altitude_m,
            submerge_m: p.submerge_m,
            current_ms: p.current_ms,
            vib_g: p.vib_g,
            vib_hz: p.vib_hz,
            cycles_per_h: p.cycles_per_h,
            power_w: p.power_w,
            cd: p.cd,
            safety: p.safety,
            vib_limit_g: p.vib_limit_g,
            temp_limit_c: p.temp_limit_c,
        }
    }

    /// 资产级覆盖（lab/env.json 里的 values）。
    fn apply_json(&mut self, v: &Json) {
        if let Some(x) = v.get("wind_ms").and_then(|x| x.as_f64()) {
            self.wind_ms = x.max(0.0);
        }
        if let Some(x) = v.get("gust").and_then(|x| x.as_f64()) {
            self.gust = x.max(1.0);
        }
        if let Some(x) = v.get("rain_mm_h").and_then(|x| x.as_f64()) {
            self.rain_mm_h = x.max(0.0);
        }
        if let Some(x) = v.get("ambient_c").and_then(|x| x.as_f64()) {
            self.ambient_c = x;
        }
        if let Some(x) = v.get("altitude_m").and_then(|x| x.as_f64()) {
            self.altitude_m = x.max(0.0);
        }
        if let Some(x) = v.get("submerge_m").and_then(|x| x.as_f64()) {
            self.submerge_m = x.max(0.0);
        }
        if let Some(x) = v.get("current_ms").and_then(|x| x.as_f64()) {
            self.current_ms = x.max(0.0);
        }
        if let Some(x) = v.get("vib_g").and_then(|x| x.as_f64()) {
            self.vib_g = x.max(0.0);
        }
        if let Some(x) = v.get("vib_hz").and_then(|x| x.as_f64()) {
            self.vib_hz = x.max(0.0);
        }
        if let Some(x) = v.get("cycles_per_h").and_then(|x| x.as_f64()) {
            self.cycles_per_h = x.max(0.0);
        }
        if let Some(x) = v.get("power_w").and_then(|x| x.as_f64()) {
            self.power_w = x.max(0.0);
        }
        if let Some(x) = v.get("cd").and_then(|x| x.as_f64()) {
            self.cd = x.clamp(0.1, 3.0);
        }
        if let Some(x) = v.get("safety").and_then(|x| x.as_f64()) {
            self.safety = x.clamp(1.0, 10.0);
        }
        if let Some(x) = v.get("vib_limit_g").and_then(|x| x.as_f64()) {
            self.vib_limit_g = x.clamp(0.1, 50.0);
        }
        if let Some(x) = v.get("temp_limit_c").and_then(|x| x.as_f64()) {
            self.temp_limit_c = x;
        }
        if let Some(x) = v.get("drop_h").and_then(|x| x.as_f64()) {
            self.drop_h = x.max(0.0);
        }
    }

    fn apply_args(&mut self, args: &HashMap<String, String>) {
        let has = |k: &str| args.contains_key(k) && lab::arg(args, k).is_some();
        if has("wind_ms") {
            self.wind_ms = lab::num_arg(args, "wind_ms", self.wind_ms).max(0.0);
        }
        if has("gust") {
            self.gust = lab::num_arg(args, "gust", self.gust).max(1.0);
        }
        if has("rain_mm_h") {
            self.rain_mm_h = lab::num_arg(args, "rain_mm_h", self.rain_mm_h).max(0.0);
        }
        if has("ambient_c") {
            self.ambient_c = lab::num_arg(args, "ambient_c", self.ambient_c);
        }
        if has("altitude_m") {
            self.altitude_m = lab::num_arg(args, "altitude_m", self.altitude_m).max(0.0);
        }
        if has("submerge_m") {
            self.submerge_m = lab::num_arg(args, "submerge_m", self.submerge_m).max(0.0);
        }
        if has("current_ms") {
            self.current_ms = lab::num_arg(args, "current_ms", self.current_ms).max(0.0);
        }
        if has("vib_g") {
            self.vib_g = lab::num_arg(args, "vib_g", self.vib_g).max(0.0);
        }
        if has("vib_hz") {
            self.vib_hz = lab::num_arg(args, "vib_hz", self.vib_hz).max(0.0);
        }
        if has("cycles_per_h") {
            self.cycles_per_h = lab::num_arg(args, "cycles_per_h", self.cycles_per_h).max(0.0);
        }
        if has("power_w") {
            self.power_w = lab::num_arg(args, "power_w", self.power_w).max(0.0);
        }
        if has("temp_limit_c") {
            self.temp_limit_c = lab::num_arg(args, "temp_limit_c", self.temp_limit_c);
        }
        if has("vib_limit_g") {
            self.vib_limit_g = lab::num_arg(args, "vib_limit_g", self.vib_limit_g);
        }
        if has("safety") {
            self.safety = lab::num_arg(args, "safety", self.safety).max(1.0);
        }
    }

    pub fn to_json(&self) -> Json {        let mut o = Json::obj();
        o.set("profile", Json::Str(self.id.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("positioning", Json::Str(self.positioning.clone()));
        o.set("drop_h", Json::Num(self.drop_h));
        o.set("wind_ms", Json::Num(self.wind_ms));
        o.set("gust", Json::Num(self.gust));
        o.set("rain_mm_h", Json::Num(self.rain_mm_h));
        o.set("ambient_c", Json::Num(self.ambient_c));
        o.set("altitude_m", Json::Num(self.altitude_m));
        o.set("submerge_m", Json::Num(self.submerge_m));
        o.set("current_ms", Json::Num(self.current_ms));
        o.set("vib_g", Json::Num(self.vib_g));
        o.set("vib_hz", Json::Num(self.vib_hz));
        o.set("cycles_per_h", Json::Num(self.cycles_per_h));
        o.set("power_w", Json::Num(self.power_w));
        o.set("cd", Json::Num(self.cd));
        o.set("safety", Json::Num(self.safety));
        o.set("vib_limit_g", Json::Num(self.vib_limit_g));
        o.set("temp_limit_c", Json::Num(self.temp_limit_c));
        o
    }
}

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn asset_root(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    let dir = root.join("deliverables").join(asset);
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有资产目录 deliverables/{}", asset)));
    }
    Ok(dir)
}

fn profile_file(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    let dir = asset_root(root, asset)?;
    let labd = dir.join(lab::DIR);
    fs::create_dir_all(&labd).map_err(|e| err("io", format!("建 lab 目录失败: {}", e)))?;
    Ok(labd.join("env.json"))
}

fn read_json_file(path: &Path) -> Option<Json> {
    let txt = fs::read_to_string(path).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

/// 没指定画像时按资产元数据猜一个：品类判断只读 asset.json 的名字/类型，
/// 猜错也没关系，用户随时可以在实验台下拉里改。
fn guess_profile(root: &Path, asset: &str) -> &'static str {
    let txt = lab::read_asset(root, asset)
        .ok()
        .map(|m| {
            let mut s = String::new();
            if let Some(v) = m.get("name").and_then(|x| x.as_str()) {
                s.push_str(v);
            }
            if let Some(v) = m.get("subject_type").and_then(|x| x.as_str()) {
                s.push(' ');
                s.push_str(v);
            }
            s
        })
        .unwrap_or_default()
        .to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| txt.contains(k));
    if has(&["battery", "电池", "储能", "电芯", "cell"]) {
        "battery-pack"
    } else if has(&["strip", "socket", "插座", "插板", "排插", "power"]) {
        "power-strip"
    } else if has(&["rack", "shelf", "货架", "支架", "横梁", "bracket", "beam"]) {
        "shelf-rack"
    } else if has(&["arm", "gimbal", "云台", "机械臂", "关节", "joint"]) {
        "robot-arm"
    } else if has(&["enclosure", "box", "机箱", "机柜", "控制盒", "chassis"]) {
        "enclosure"
    } else if has(&["car", "vehicle", "车身", "车载", "底盘", "bumper"]) {
        "auto-part"
    } else {
        "micro-drone"
    }
}

/// 解析某资产的环境参数：显式 profile > 资产覆盖 > 默认画像。
///
/// 资产的 `lab/env.json` 只存覆盖值，所以产品定位（默认画像）升级后
/// 没被覆盖的字段会自动跟着变。
pub fn resolve(root: &Path, asset: &str, args: &HashMap<String, String>) -> Result<Env, ToolError> {
    let saved = profile_file(root, asset)
        .ok()
        .and_then(|p| read_json_file(&p));
    let saved_id = saved
        .as_ref()
        .and_then(|s| s.get("profile"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let arg_id = lab::arg(args, "profile").map(|s| s.to_string());
    let id = arg_id
        .or(saved_id)
        .unwrap_or_else(|| guess_profile(root, asset).to_string());
    let p = find_profile(&id)
        .ok_or_else(|| err("not_found", format!("没有画像 {}（用 lab.env 列全部）", id)))?;
    let mut e = Env::from_profile(p);
    if let Some(v) = saved.as_ref().and_then(|s| s.get("values")) {
        e.apply_json(v);
    }
    e.apply_args(args);
    Ok(e)
}

/// `lab.env`：产品定位画像的 list / get / save / reset。
pub fn profile(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = lab::arg(args, "action").unwrap_or("list");
    match action {
        "list" => {
            let mut o = Json::obj();
            o.set("count", Json::Num(PROFILES.len() as f64));
            o.set(
                "profiles",
                Json::Arr(PROFILES.iter().map(profile_json).collect()),
            );
            o.set(
                "note",
                Json::Str("画像是「产品定位 → 环境参数 + 判据阈值」的映射；资产可用 save 覆盖个别字段".into()),
            );
            Ok(o)
        }
        "get" => {
            let asset = lab::arg(args, "asset")
                .ok_or_else(|| err("usage", "get 需要 asset（deliverables/<name>）"))?;
            let e = resolve(root, asset, args)?;
            let saved = profile_file(root, asset)
                .ok()
                .and_then(|p| read_json_file(&p));
            let mut o = Json::obj();
            o.set("asset", Json::Str(asset.into()));
            o.set("values", e.to_json());
            o.set(
                "overrides",
                saved
                    .as_ref()
                    .and_then(|s| s.get("values"))
                    .cloned()
                    .unwrap_or_else(Json::obj),
            );
            o.set(
                "file",
                Json::Str(format!("deliverables/{}/{}", asset, PROFILE_SUB)),
            );
            Ok(o)
        }
        "save" => {
            let asset = lab::arg(args, "asset")
                .ok_or_else(|| err("usage", "save 需要 asset（deliverables/<name>）"))?;
            let e = resolve(root, asset, args)?;
            let mut f = Json::obj();
            f.set("profile", Json::Str(e.id.clone()));
            f.set("values", e.to_json());
            let path = profile_file(root, asset)?;
            fs::write(&path, f.to_pretty()).map_err(|e| err("io", format!("写 env.json 失败: {}", e)))?;
            let mut o = Json::obj();
            o.set("saved", Json::Bool(true));
            o.set("asset", Json::Str(asset.into()));
            o.set("profile", Json::Str(e.id.clone()));
            o.set("values", e.to_json());
            o.set(
                "file",
                Json::Str(format!("deliverables/{}/{}", asset, PROFILE_SUB)),
            );
            Ok(o)
        }
        "reset" => {
            let asset = lab::arg(args, "asset")
                .ok_or_else(|| err("usage", "reset 需要 asset（deliverables/<name>）"))?;
            let path = profile_file(root, asset)?;
            let existed = path.is_file();
            if existed {
                fs::remove_file(&path).map_err(|e| err("io", format!("删 env.json 失败: {}", e)))?;
            }
            let mut o = Json::obj();
            o.set("reset", Json::Bool(true));
            o.set("existed", Json::Bool(existed));
            o.set("asset", Json::Str(asset.into()));
            Ok(o)
        }
        _ => Err(err("usage", "action 只能是 list / get / save / reset")),
    }
}

/* -------------------------------- 物理模型 -------------------------------- */

/// 空气密度（kg/m³）：标准大气随海拔递减，再按温度修正。
pub fn air_density(altitude_m: f64, t_c: f64) -> f64 {
    let alt = altitude_m.max(0.0);
    let base = 1.225 * (1.0 - 2.255_77e-5 * alt).max(0.05).powf(4.2559);
    let t_k = (t_c + 273.15).max(150.0);
    base * (288.15 / t_k)
}

/// 对流换热系数 W/(m²·K)：空气用「自然对流 + 强迫对流」经验式，水用强迫对流。
pub fn h_conv(v_ms: f64, submerged: bool) -> f64 {
    let v = v_ms.max(0.0);
    if submerged {
        return 200.0 + 140.0 * v;
    }
    let forced = 10.45 - v + 10.0 * v.sqrt();
    forced.max(4.0)
}

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn mk_crit(key: &str, label: &str, unit: &str, op: &str, value: f64) -> Json {
    let mut o = Json::obj();
    o.set("key", Json::Str(key.into()));
    o.set("label", Json::Str(label.into()));
    o.set("unit", Json::Str(unit.into()));
    o.set("op", Json::Str(op.into()));
    o.set("value", Json::Num((value * 1000.0).round() / 1000.0));
    o
}

fn judge(op: &str, actual: f64, limit: f64) -> bool {
    match op {
        "<=" => actual <= limit * (1.0 + 1e-9),
        ">=" => actual >= limit * (1.0 - 1e-9),
        "<" => actual < limit,
        ">" => actual > limit,
        _ => actual <= limit,
    }
}

/* ------------------------------ 混合条件求解 ------------------------------ */

/// `lab.mix`：风 + 雨 + 浸水 + 温度 + 振动叠加，一次求解出结论与曲线。
pub fn mix(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let env = resolve(root, &asset, args)?;
    let material_id = lab::arg(args, "material").unwrap_or("aluminum6061").to_string();
    let mat = lab::find_mat(&material_id)
        .ok_or_else(|| err("not_found", format!("没有材料 {}（用 lab.material 列出）", material_id)))?;
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let cells = lab::num_arg(args, "cells", 6.0).clamp(3.0, 16.0) as usize;
    let wall = lab::num_arg(args, "wall_cells", 0.0).max(0.0).round() as usize;
    let ribs = lab::num_arg(args, "ribs", 0.0).clamp(0.0, 4.0).round() as usize;
    let duration_s = lab::num_arg(args, "duration_s", 600.0).clamp(10.0, 36000.0);

    // 质量与尺寸：与 lab.mass 同一口径
    let mut ma: HashMap<String, String> = HashMap::new();
    ma.insert("asset".into(), asset.clone());
    ma.insert("material".into(), mat.id.into());
    ma.insert("scale".into(), scale.to_string());
    if let Some(v) = lab::arg(args, "mass_kg") {
        ma.insert("mass_kg".into(), v.to_string());
    }
    let mj = lab::mass(root, &ma)?;
    let mass_kg = mj.get("mass_kg").and_then(|x| x.as_f64()).unwrap_or(1.0).max(1e-4);
    let size = mj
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

    // 1) 环境介质：空气密度 / 浸没比例
    let rho_air = air_density(env.altitude_m, env.ambient_c);
    let submerge_ratio = (env.submerge_m / sz).clamp(0.0, 1.0);
    let submerged = submerge_ratio > 1e-3;

    // 2) 风载：阵风动压 × 迎风面积 × 阻力系数
    let v_gust = env.wind_ms * env.gust;
    let a_front = sy * sz;
    let f_wind = if submerged {
        0.0
    } else {
        0.5 * rho_air * v_gust * v_gust * env.cd * a_front
    };

    // 3) 雨载：质量通量 × 雨滴末速作用在迎雨面
    let f_rain = if submerged {
        0.0
    } else {
        (env.rain_mm_h / 3600.0) * 9.0 * (sx * sy)
    };

    // 4) 水：浮力 + 水流阻力（全浸按比例算湿润体积）
    let vol_mat = mass_kg / (mat.rho.max(1.0));
    let f_buoy = if submerged {
        RHO_W * G0 * vol_mat * submerge_ratio
    } else {
        0.0
    };
    let f_current = if submerged {
        0.5 * RHO_W * env.current_ms * env.current_ms * env.cd * a_front
    } else {
        0.0
    };

    // 5) 温度：体热源 + 表面对流，先按室温物性解一次再看是否需要折减模量
    let v_conv = if submerged { env.current_ms } else { v_gust };
    // 强迫对流（风道/风扇）：把流道内风速折成换热系数的提升
    let fan_ms = lab::num_arg(args, "fan_ms", 0.0).max(0.0);
    let fan_boost = if fan_ms > 0.01 { 1.0 + 1.5 * (fan_ms / 3.0).powf(0.7) } else { 1.0 };
    let h_eff = h_conv(v_conv, submerged)
        * if env.rain_mm_h > 0.0 && !submerged { 1.1 } else { 1.0 }
        * fan_boost;
    let e0 = mat.e_gpa * 1e9;
    let g0 = fea::build_ex(cells, cells, cells, sx, sy, sz, wall, ribs, e0, mat.nu, mat.k_wmk);
    let (t_ss, thermal_faces, _tres) = fea::thermal(&g0, mat.k_wmk, env.power_w, h_eff, env.ambient_c);
    // 温度对材料折减：到耐温上限时强度降 30%、模量降 25%
    let t_span = (mat.t_max_c - 25.0).max(1.0);
    let t_ratio = ((t_ss - 25.0) / t_span).clamp(0.0, 1.0);
    let strength_t = mat.strength_mpa * (1.0 - 0.30 * t_ratio);
    let e_t = e0 * (1.0 - 0.25 * t_ratio);

    // 6) 用折减后的模量重建网格（刚度阵只算一次，成本很低）
    let g = if (e_t - e0).abs() > 1e-6 {
        fea::build_ex(cells, cells, cells, sx, sy, sz, wall, ribs, e_t, mat.nu, mat.k_wmk)
    } else {
        g0
    };
    let vol_grid = g.volume().max(1e-12);
    let rho_eff = mass_kg / vol_grid;

    // 7) 振动：共振放大（单自由度，ζ=3%）后的伪静载
    let f1 = fea::first_mode(&g, rho_eff, 5);
    let zeta = 0.03;
    let ratio = if f1 > 1e-6 { env.vib_hz / f1 } else { 0.0 };
    let denom = (1.0 - ratio * ratio).powi(2) + (2.0 * zeta * ratio).powi(2);
    let q = if denom > 1e-9 {
        (1.0 / denom.sqrt()).min(25.0)
    } else {
        25.0
    };
    // 减振安装：给了隔振器频率就用传递率（弹簧-阻尼单自由度）代替共振放大
    let iso_hz = lab::num_arg(args, "isolate_hz", 0.0);
    let q = if iso_hz > 0.0 {
        let iso_zeta = lab::num_arg(args, "isolate_zeta", 0.08).clamp(0.01, 0.5);
        let r = env.vib_hz / iso_hz.max(1e-6);
        let t = (((1.0 + (2.0 * iso_zeta * r).powi(2))
            / ((1.0 - r * r).powi(2) + (2.0 * iso_zeta * r).powi(2))))
            .sqrt();
        t.clamp(0.0, 25.0)
    } else {
        q
    };
    let vib_ampl_g = env.vib_g * q;

    // 8) 合成载荷：x 向（风 + 水流）、z 向（重力 − 浮力 + 雨 + 冰 + 振动）
    let a_x = (f_wind + f_current) / (mass_kg * G0);
    // 冰载：按表面积 × 冰厚 × 冰密度加重
    let ice_mm = lab::num_arg(args, "ice_mm", 0.0).max(0.0);
    let a_surf_est = 2.0 * (sx * sy + sy * sz + sx * sz);
    let ice_mass = 900.0 * (ice_mm / 1000.0) * a_surf_est;
    let ice_ratio = if mass_kg > 0.0 { ice_mass / mass_kg } else { 0.0 };
    let a_down = 1.0 - f_buoy / (mass_kg * G0) + f_rain / (mass_kg * G0) + vib_ampl_g + ice_ratio;

    // 9) 线性叠加：两个方向的单位解先各算一次
    let ux = fea::unit_disp(&g, rho_eff, 0);
    let uz = fea::unit_disp(&g, rho_eff, 2);
    let mut u = vec![0.0f64; g.nfree];
    for i in 0..g.nfree {
        u[i] = a_x * ux.get(i).copied().unwrap_or(0.0) + a_down * uz.get(i).copied().unwrap_or(0.0);
    }
    let (max_vm, max_defl, vm) = fea::stress_of(&g, &u);

    // 组1 折减：环境老化（紫外/湿热/盐雾）× 增材工艺各向异性
    let years = lab::num_arg(args, "aging_years", -1.0);
    let years = if years >= 0.0 {
        years
    } else {
        match env.id.as_str() {
            "outdoor-fixed" => 8.0,
            "underwater" => 3.0,
            "auto-part" | "vehicle" => 8.0,
            "battery-pack" => 6.0,
            _ => 2.0,
        }
    };
    let corrosive = matches!(env.id.as_str(), "outdoor-fixed" | "underwater" | "vehicle" | "auto-part");
    let k_env = if corrosive { 0.020 } else { 0.010 };
    let aging_factor = (1.0 - k_env * years).clamp(0.55, 1.0);
    let orient = lab::arg(args, "print_orientation").unwrap_or("isotropic");
    let print_factor = match orient {
        "flat" | "xy" => 1.0,
        "45" => 0.85,
        "vertical" | "z" => 0.60,
        _ => 1.0,
    };
    let knockdown = (aging_factor * print_factor).clamp(0.3, 1.0);

    let strength_pa = strength_t * 1e6 * knockdown;
    let safety = if max_vm > 0.0 {
        (strength_pa / max_vm).min(999.0)
    } else {
        999.0
    };
    let defl_mm = max_defl * 1000.0;

    // 10) 屈曲与疲劳（与 fea 同一套公式）
    let t_wall = if g.wall > 0 {
        g.wall as f64 * (g.hx + g.hy + g.hz) / 3.0
    } else {
        0.0
    };
    let b_panel = sy.min(sz) / (g.ribs as f64 + 1.0);
    let sigma_cr = fea::buckling_critical_pa(e_t, mat.nu, t_wall, b_panel);
    let buck = fea::buckling_margin(e_t, mat.nu, t_wall, b_panel, max_vm);
    let fatigue_life = fea::fatigue_life_h(max_vm, strength_pa, 8.0, env.cycles_per_h);

    // 组1：实测载荷谱回灌（lab/spectrum.csv：level_g,cycles），Miner 线性累积
    let mut spectrum_damage = 0.0f64;
    let mut spectrum_note = "未提供 lab/spectrum.csv，按单级幅值算疲劳".to_string();
    if let Ok(txt) = fs::read_to_string(lab::lab_dir(root, &asset)?.join("spectrum.csv")) {
        let mass_scale = if a_down.abs() > 1e-9 { 1.0 / a_down.abs() } else { 1.0 };
        let mut levels = 0usize;
        for line in txt.lines().skip(1) {
            let parts: Vec<&str> = line.split(|c| c == ',' || c == ';' || c == '\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let lvl: f64 = parts[0].trim().parse().unwrap_or(0.0);
            let cyc: f64 = parts[1].trim().parse().unwrap_or(0.0);
            if lvl <= 0.0 || cyc <= 0.0 {
                continue;
            }
            // 幅值按载荷比缩放到当前应力水平
            let sigma_a = max_vm * lvl * mass_scale;
            let life = fea::fatigue_life_h(sigma_a, strength_pa, 8.0, 1.0);
            if life.is_finite() && life > 0.0 {
                spectrum_damage += cyc / life;
                levels += 1;
            }
        }
        if levels > 0 {
            spectrum_note = format!("{} 级载荷谱，Miner 损伤 {:.4}（≥1 即寿命用尽）", levels, spectrum_damage);
        }
    }
    let spectrum_life_h = if spectrum_damage > 0.0 {
        (1.0 / spectrum_damage).min(999_999_999.0)
    } else {
        999_999_999.0
    };

    // 组1：NVH 简化评级（按振动过载占限值的比例，A/B/C 三档）
    let vib_ratio = if env.vib_limit_g > 1e-9 { vib_ampl_g / env.vib_limit_g } else { 0.0 };
    let nvh_grade = if vib_ratio <= 0.5 { "A" } else if vib_ratio <= 1.0 { "B" } else { "C" };

    // 判据：阈值全部来自画像（不同定位不同阈值），覆盖值以 env 为准
    let mut crit: Vec<Json> = vec![
        mk_crit("safety_factor", "安全系数", "", ">=", env.safety),
        mk_crit("max_temp_c", "最高温度", "℃", "<=", env.temp_limit_c),
        mk_crit("vib_ampl_g", "振动放大过载", "g", "<=", env.vib_limit_g),
        mk_crit(
            "wind_drift_mm",
            "风载横向偏移",
            "mm",
            "<=",
            (sx.max(sy).max(sz) * 1000.0 * 0.02).max(1.0),
        ),
        mk_crit("buckling_margin", "屈曲裕度", "", ">=", 1.5),
        mk_crit("fatigue_life_h", "疲劳寿命", "h", ">=", 1000.0),
    ];
    if submerged {
        crit.push(mk_crit("net_gravity_g", "净重力（正=会下沉）", "g", ">=", 0.05));
    }
    if spectrum_damage > 0.0 {
        crit.push(mk_crit("spectrum_life_h", "载荷谱寿命", "h", ">=", 1.0));
    }
    if let Some(raw) = lab::arg(args, "criteria") {
        if let Ok(patch) = json::parse(raw) {
            if let Some(list) = patch.as_arr() {
                for c in list {
                    let key = c.get("key").and_then(|x| x.as_str()).unwrap_or("");
                    if key.is_empty() {
                        continue;
                    }
                    crit.push(mk_crit(
                        key,
                        c.get("label").and_then(|x| x.as_str()).unwrap_or(key),
                        c.get("unit").and_then(|x| x.as_str()).unwrap_or(""),
                        c.get("op").and_then(|x| x.as_str()).unwrap_or("<="),
                        c.get("value").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    ));
                }
            }
        }
    }

    let net_gravity_g = 1.0 - f_buoy / (mass_kg * G0);
    let mut rows: Vec<Json> = Vec::new();
    let mut pass = true;
    for c in crit.iter() {
        let key = c.get("key").and_then(|x| x.as_str()).unwrap_or("");
        let op = c.get("op").and_then(|x| x.as_str()).unwrap_or("<=");
        let limit = c.get("value").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let actual = match key {
            "safety_factor" => Some(safety),
            "max_stress_mpa" => Some(max_vm / 1e6),
            "max_temp_c" => Some(t_ss),
            "vib_ampl_g" => Some(vib_ampl_g),
            "wind_drift_mm" => Some(defl_mm),
            "buckling_margin" => Some(buck),
            "fatigue_life_h" => Some(fatigue_life),
            "net_gravity_g" => Some(net_gravity_g),
            "spectrum_life_h" => Some(spectrum_life_h),
            "mass_kg" => Some(mass_kg),
            _ => None,
        };
        let ok = actual.map(|a| judge(op, a, limit)).unwrap_or(false);
        if !ok {
            pass = false;
        }
        let mut o = c.clone();
        o.set("limit", Json::Num(rnd(limit)));
        o.set("actual", Json::Num(rnd(actual.unwrap_or(0.0))));
        o.set("pass", Json::Bool(ok));
        rows.push(o);
    }
    let violations: Vec<Json> = rows
        .iter()
        .filter(|r| !r.get("pass").and_then(|b| b.as_bool()).unwrap_or(true))
        .cloned()
        .collect();
    // 人话结论：哪里超了 + 改什么，Agent 直接转述给用户
    let (adv, concl_line) = advice(&rows, &env.name);

    // 11) 曲线一：温度随时间（集中热容，用表面面积与对流系数估时间常数）
    let a_surf = 2.0 * (sx * sy + sy * sz + sx * sz);
    let tau = (mass_kg * mat.cp) / (h_eff * a_surf).max(1e-6);
    let npts = 12usize;
    let mut t_series: Vec<Json> = Vec::new();
    let mut temp_series: Vec<Json> = Vec::new();
    for i in 0..npts {
        let t = duration_s * i as f64 / (npts - 1) as f64;
        let temp = env.ambient_c + (t_ss - env.ambient_c) * (1.0 - (-t / tau).exp());
        t_series.push(Json::Num(rnd(t)));
        temp_series.push(Json::Num(rnd(temp)));
    }

    // 12) 曲线二：风速扫掠（0 → 阵风上限），应力靠位移线性缩放
    let mut w_series: Vec<Json> = Vec::new();
    let mut s_series: Vec<Json> = Vec::new();
    let mut d_series: Vec<Json> = Vec::new();
    for i in 0..6 {
        let frac = i as f64 / 5.0;
        let v = v_gust * frac;
        let ax = if submerged {
            (f_current * frac * frac) / (mass_kg * G0)
        } else {
            (0.5 * rho_air * v * v * env.cd * a_front) / (mass_kg * G0)
        };
        let mut uu = vec![0.0f64; g.nfree];
        for k in 0..g.nfree {
            uu[k] = ax * ux.get(k).copied().unwrap_or(0.0) + a_down * uz.get(k).copied().unwrap_or(0.0);
        }
        let (vm2, df2, _) = fea::stress_of(&g, &uu);
        w_series.push(Json::Num(rnd(v)));
        s_series.push(Json::Num(rnd(vm2 / 1e6)));
        d_series.push(Json::Num(rnd(df2 * 1000.0)));
    }

    let mut series = Json::obj();
    let mut ts = Json::obj();
    ts.set("t_s", Json::Arr(t_series));
    ts.set("temp_c", Json::Arr(temp_series));
    ts.set("tau_s", Json::Num(rnd(tau)));
    series.set("temp", ts);
    let mut ws = Json::obj();
    ws.set("v_ms", Json::Arr(w_series));
    ws.set("stress_mpa", Json::Arr(s_series));
    ws.set("defl_mm", Json::Arr(d_series));
    series.set("wind", ws);

    let mut summary = Json::obj();
    summary.set("profile", Json::Str(env.id.clone()));
    summary.set("profile_name", Json::Str(env.name.clone()));
    summary.set("positioning", Json::Str(env.positioning.clone()));
    summary.set("material", Json::Str(mat.id.into()));
    summary.set("mass_kg", Json::Num(rnd(mass_kg)));
    summary.set(
        "size_m",
        Json::Arr(vec![Json::Num(rnd(sx)), Json::Num(rnd(sy)), Json::Num(rnd(sz))]),
    );
    summary.set("air_density", Json::Num(rnd(rho_air)));
    summary.set("wind_gust_ms", Json::Num(rnd(v_gust)));
    summary.set("wind_force_n", Json::Num(rnd(f_wind)));
    summary.set("rain_force_n", Json::Num(rnd(f_rain)));
    summary.set("current_force_n", Json::Num(rnd(f_current)));
    summary.set("buoyancy_n", Json::Num(rnd(f_buoy)));
    summary.set("buoyancy_ratio", Json::Num(rnd(f_buoy / (mass_kg * G0))));
    summary.set("submerge_ratio", Json::Num(rnd(submerge_ratio)));
    summary.set("h_conv", Json::Num(rnd(h_eff)));
    summary.set("max_temp_c", Json::Num(rnd(t_ss)));
    summary.set("first_freq_hz", Json::Num(rnd(f1)));
    summary.set("resonance_ratio", Json::Num(rnd(ratio)));
    summary.set("vib_amplification", Json::Num(rnd(q)));
    summary.set("vib_ampl_g", Json::Num(rnd(vib_ampl_g)));
    summary.set("accel_x_g", Json::Num(rnd(a_x)));
    summary.set("accel_down_g", Json::Num(rnd(a_down)));
    summary.set("max_stress_mpa", Json::Num(rnd(max_vm / 1e6)));
    summary.set("max_defl_mm", Json::Num(rnd(defl_mm)));
    summary.set("strength_mpa_t", Json::Num(rnd(strength_t)));
    summary.set("safety_factor", Json::Num(rnd(safety)));
    summary.set("buckling_margin", Json::Num(rnd(buck)));
    summary.set("buckling_critical_mpa", Json::Num(rnd(sigma_cr / 1e6)));
    summary.set("fatigue_life_h", Json::Num(rnd(fatigue_life)));
    summary.set("cycles_per_h", Json::Num(rnd(env.cycles_per_h)));
    // 组1 附加：老化 / 工艺各向异性 / 隔振 / 冰载 / 风道 / 载荷谱 / NVH
    summary.set("aging_years", Json::Num(rnd(years)));
    summary.set("aging_factor", Json::Num(rnd(aging_factor)));
    summary.set("print_orientation", Json::Str(orient.into()));
    summary.set("print_factor", Json::Num(rnd(print_factor)));
    summary.set("knockdown", Json::Num(rnd(knockdown)));
    summary.set("fan_ms", Json::Num(rnd(fan_ms)));
    summary.set("fan_boost", Json::Num(rnd(fan_boost)));
    summary.set("isolate_hz", Json::Num(rnd(iso_hz)));
    summary.set("ice_mm", Json::Num(rnd(ice_mm)));
    summary.set("ice_mass_kg", Json::Num(rnd(ice_mass)));
    summary.set("spectrum_damage", Json::Num(rnd(spectrum_damage)));
    summary.set("spectrum_life_h", Json::Num(rnd(spectrum_life_h)));
    summary.set("spectrum_note", Json::Str(spectrum_note));
    summary.set("nvh_grade", Json::Str(nvh_grade.into()));
    summary.set("nvh_ratio", Json::Num(rnd(vib_ratio)));

    let mut grid = Json::obj();
    grid.set("nx", Json::Num(g.nx as f64));
    grid.set("ny", Json::Num(g.ny as f64));
    grid.set("nz", Json::Num(g.nz as f64));
    grid.set("wall_cells", Json::Num(g.wall as f64));
    grid.set("ribs", Json::Num(g.ribs as f64));
    grid.set("cells", Json::Num(g.solid_cells as f64));
    grid.set("dof", Json::Num(g.nfree as f64));
    grid.set("density_eff", Json::Num(rnd(rho_eff)));
    grid.set("thermal_faces", Json::Num(thermal_faces as f64));

    let mut cloud = Json::obj();
    cloud.set("nx", Json::Num(g.nx as f64));
    cloud.set("ny", Json::Num(g.ny as f64));
    cloud.set("nz", Json::Num(g.nz as f64));
    cloud.set(
        "vm_mpa",
        Json::Arr(vm.iter().map(|v| Json::Num(rnd(v / 1e6))).collect()),
    );

    let mut limits = Json::obj();
    limits.set("model", Json::Str("体素 hex8 线弹性：wall_cells=0 时是等效实体块（截面偏厚、安全系数偏乐观），要判薄壁件请把 wall_cells 设 1/2 并配合 ribs".into()));
    limits.set("air", Json::Str("ρ=1.225·(1−2.25577e-5·h)^4.2559·(288.15/T)，风载 F=½ρV²·Cd·A".into()));
    limits.set("rain", Json::Str("雨载按质量通量 m=rain/3600 kg/(m²·s) × 雨滴末速 9 m/s，通常远小于风载".into()));
    limits.set("water", Json::Str("浸没比例=min(深度/高度,1)；浮力=ρ_w·g·V·比例；水流阻力=½ρ_w·v²·Cd·A".into()));
    limits.set("thermal", Json::Str("体热源 + 表面对流稳态传导；换热系数按风速/流速的经验式，雨天再乘 1.1".into()));
    limits.set("vibration", Json::Str("单自由度共振放大 Q=1/√((1−r²)²+(2ζr)²)，ζ=0.03、封顶 25；r=vib_hz/f1".into()));
    limits.set("combine", Json::Str("线弹性叠加：x 向（风+水流）与 z 向（净重力+雨+振动）各解一次单位载荷再线性组合".into()));
    limits.set("not_modeled", Json::Str("塑性 / 接触 / 流固耦合 / 空化 / 盐雾腐蚀 / 多轴临界面疲劳".into()));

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
    res.set("env", env.to_json());
    res.set("summary", summary);
    res.set("criteria", Json::Arr(rows));
    res.set("advice", Json::Arr(adv));
    res.set("conclusion", Json::Str(concl_line));
    res.set("violation_count", Json::Num(violations.len() as f64));
    res.set("violations", Json::Arr(violations));
    res.set(
        "verdict",
        Json::Str(if pass {
            format!("合格：{} 条件下风/雨/水/热/振动的合成载荷都在判据内", env.name)
        } else {
            format!("不合格：{} 条件下有超限项，按 violations 改材料或结构（壳厚/加强筋）后重跑", env.name)
        }),
    );
    res.set("grid", grid);
    res.set("cloud", cloud);
    res.set("series", series);
    res.set("limits", limits);

    let dir_path = asset_root(root, &asset)?.join(lab::DIR);
    fs::create_dir_all(&dir_path).map_err(|e| err("io", format!("建 lab 目录失败: {}", e)))?;
    let path = dir_path.join("mix.json");
    fs::write(&path, res.to_pretty()).map_err(|e| err("io", format!("写 mix.json 失败: {}", e)))?;
    let mut out = res;
    out.set("result_file", Json::Str(format!("deliverables/{}/lab/mix.json", asset)));
    Ok(out)
}

/* -------------------------------- 证据链 -------------------------------- */

fn lab_file(root: &Path, asset: &str, name: &str) -> Option<Json> {
    let p = root.join("deliverables").join(asset).join(lab::DIR).join(name);
    read_json_file(&p)
}

fn spec_file(root: &Path, asset: &str) -> Option<Json> {
    let p = root
        .join("deliverables")
        .join(asset)
        .join("spec")
        .join("lab.json");
    read_json_file(&p)
}

/// 把四份实验结果折成「哪一关过没过」，供验证台与证据链直接显示。
pub fn attach(root: &Path, asset: &str) -> Json {
    let spec = spec_file(root, asset);
    let fea = lab_file(root, asset, "fea.json");
    let rework = lab_file(root, asset, "rework.json");
    let mix = lab_file(root, asset, "mix.json");

    let mut o = Json::obj();
    let spec_status = match &spec {
        None => "missing",
        Some(s) => {
            let lr = s
                .get("meta")
                .and_then(|m| m.get("last_result"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            match lr {
                "pass" => "pass",
                "unresolved" => "fail",
                _ => "pending",
            }
        }
    };
    o.set("spec", Json::Str(spec_status.into()));
    o.set(
        "fea",
        Json::Str(match &fea {
            None => "missing",
            Some(f) => {
                if f.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass"
                } else {
                    "fail"
                }
            }
        }
        .into()),
    );
    o.set(
        "rework",
        Json::Str(match &rework {
            None => "missing",
            Some(r) => {
                if r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass"
                } else {
                    "fail"
                }
            }
        }
        .into()),
    );
    o.set(
        "mix",
        Json::Str(match &mix {
            None => "missing",
            Some(m) => {
                if m.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass"
                } else {
                    "fail"
                }
            }
        }
        .into()),
    );
    // PC-15/16：装配静力与逐零件子模型 FEA 状态（验证台直接显示）
    let asm = lab_file(root, asset, "assembly.json");
    let pfea = lab_file(root, asset, "part_fea.json");
    o.set(
        "assembly",
        Json::Str(match &asm {
            None => "missing",
            Some(a) => {
                if a.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass"
                } else {
                    "fail"
                }
            }
        }
        .into()),
    );
    o.set(
        "part_fea",
        Json::Str(match &pfea {
            None => "missing",
            Some(p) => {
                if p.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass"
                } else {
                    "fail"
                }
            }
        }
        .into()),
    );
    let hotspots_src = fs::read_to_string(
        root.join("deliverables").join(asset).join("analysis").join("hotspots.json"),
    )
    .ok()
    .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    .and_then(|h| h.get("source").and_then(|x| x.as_str()).map(|s| s.to_string()))
    .unwrap_or_default();
    o.set("hotspots_source", Json::Str(hotspots_src));
    o.set(
        "profile",
        Json::Str(
            mix.as_ref()
                .and_then(|m| m.get("summary"))
                .and_then(|s| s.get("profile"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    o.set(
        "safety_factor",
        Json::Num(
            fea.as_ref()
                .and_then(|f| f.get("summary"))
                .and_then(|s| s.get("safety_factor"))
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
        ),
    );
    o.set(
        "mix_safety_factor",
        Json::Num(
            mix.as_ref()
                .and_then(|m| m.get("summary"))
                .and_then(|s| s.get("safety_factor"))
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
        ),
    );
    // 上一次整链路实验的结论（由 lab.experiment 回灌）
    let con = lab_file(root, asset, "conclusion.json");
    o.set(
        "verdict",
        Json::Str(
            con.as_ref()
                .and_then(|c| c.get("verdict"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    o.set(
        "experiment_pass",
        match &con {
            Some(c) => c.get("pass").cloned().unwrap_or(Json::Null),
            None => Json::Null,
        },
    );
    o.set(
        "experiment_at",
        Json::Num(
            con.as_ref()
                .and_then(|c| c.get("at"))
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
        ),
    );
    o
}

/// `lab.evidence`：把 spec / fea / rework / mix 聚合成一份证据链文件。
pub fn evidence(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let d = root.join("deliverables").join(&asset);
    if !d.is_dir() {
        return Err(err("not_found", format!("没有资产目录 deliverables/{}", asset)));
    }

    let mut rows: Vec<Json> = Vec::new();
    let mut missing: Vec<Json> = Vec::new();
    let mut pass_all = true;
    let mut checked = 0usize;

    let push = |rows: &mut Vec<Json>,
                missing: &mut Vec<Json>,
                key: &str,
                label: &str,
                present: bool,
                pass: bool,
                file: &str,
                detail: Json| {
        let mut o = Json::obj();
        o.set("key", Json::Str(key.into()));
        o.set("label", Json::Str(label.into()));
        o.set("present", Json::Bool(present));
        if present {
            o.set("pass", Json::Bool(pass));
        } else {
            o.set("pass", Json::Null);
            missing.push(Json::Str(label.into()));
        }
        o.set("file", Json::Str(file.into()));
        o.set("detail", detail);
        rows.push(o);
    };

    // 分支树
    let spec = spec_file(root, &asset);
    let spec_pass = spec
        .as_ref()
        .map(|s| {
            s.get("meta")
                .and_then(|m| m.get("last_result"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                == "pass"
        })
        .unwrap_or(false);
    let mut spec_detail = Json::obj();
    if let Some(s) = &spec {
        let hist = s.get("history").and_then(|h| h.as_arr()).map(|a| a.len()).unwrap_or(0);
        spec_detail.set("history_attempts", Json::Num(hist as f64));
        spec_detail.set(
            "spec_version",
            s.get("spec_version").cloned().unwrap_or(Json::Str("v1".into())),
        );
    }
    push(
        &mut rows,
        &mut missing,
        "spec",
        "实验分支树",
        spec.is_some(),
        spec_pass,
        &format!("deliverables/{}/spec/lab.json", asset),
        spec_detail,
    );

    // 有限元
    let fea = lab_file(root, &asset, "fea.json");
    let mut fea_detail = Json::obj();
    if let Some(f) = &fea {
        if let Some(s) = f.get("summary") {
            for k in [
                "max_stress_mpa",
                "safety_factor",
                "max_defl_mm",
                "first_freq_hz",
                "buckling_margin",
                "fatigue_life_h",
            ] {
                if let Some(x) = s.get(k) {
                    fea_detail.set(k, x.clone());
                }
            }
        }
    }
    push(
        &mut rows,
        &mut missing,
        "fea",
        "连续体（应力/模态/热）",
        fea.is_some(),
        fea.as_ref()
            .and_then(|f| f.get("pass"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        &format!("deliverables/{}/lab/fea.json", asset),
        fea_detail,
    );

    // 自动返工
    let rework = lab_file(root, &asset, "rework.json");
    let mut rw_detail = Json::obj();
    if let Some(r) = &rework {
        for k in ["final_material", "final_wall_cells", "final_mass_kg", "mass_budget_kg", "attempts"] {
            if let Some(x) = r.get(k) {
                rw_detail.set(k, x.clone());
            }
        }
    }
    push(
        &mut rows,
        &mut missing,
        "rework",
        "自动返工收敛",
        rework.is_some(),
        rework
            .as_ref()
            .and_then(|r| r.get("pass"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        &format!("deliverables/{}/lab/rework.json", asset),
        rw_detail,
    );

    // 混合环境
    let mixj = lab_file(root, &asset, "mix.json");
    let mut mix_detail = Json::obj();
    if let Some(m) = &mixj {
        if let Some(s) = m.get("summary") {
            for k in [
                "profile_name",
                "safety_factor",
                "max_temp_c",
                "vib_ampl_g",
                "buoyancy_ratio",
                "fatigue_life_h",
            ] {
                if let Some(x) = s.get(k) {
                    mix_detail.set(k, x.clone());
                }
            }
        }
    }
    push(
        &mut rows,
        &mut missing,
        "mix",
        "混合环境（风/雨/水/热/振动）",
        mixj.is_some(),
        mixj
            .as_ref()
            .and_then(|m| m.get("pass"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        &format!("deliverables/{}/lab/mix.json", asset),
        mix_detail,
    );

    for r in rows.iter() {
        if r.get("present").and_then(|x| x.as_bool()).unwrap_or(false) {
            checked += 1;
            if !r.get("pass").and_then(|x| x.as_bool()).unwrap_or(true) {
                pass_all = false;
            }
        } else {
            pass_all = false;
        }
    }

    let mut res = Json::obj();
    res.set("asset", Json::Str(asset.clone()));
    res.set("solver", Json::Str(SOLVER.into()));
    res.set("pass", Json::Bool(pass_all));
    res.set("checked", Json::Num(checked as f64));
    res.set("total", Json::Num(rows.len() as f64));
    res.set("missing", Json::Arr(missing.clone()));
    res.set("items", Json::Arr(rows));
    res.set("attach", attach(root, &asset));
    res.set(
        "verdict",
        Json::Str(if pass_all {
            "证据链完整：分支树、有限元、返工、混合环境全部合格".into()
        } else if missing.is_empty() {
            "证据链完整但有不合格项，按 items 里的 detail 定位".into()
        } else {
            format!(
                "证据链不完整：还缺 {} 项（先跑对应实验）",
                missing.len()
            )
        }),
    );
    let dir = root.join("deliverables").join(&asset).join(lab::DIR);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 lab 目录失败: {}", e)))?;
    let path = dir.join("evidence.json");
    fs::write(&path, res.to_pretty()).map_err(|e| err("io", format!("写 evidence.json 失败: {}", e)))?;
    let mut out = res;
    out.set("result_file", Json::Str(format!("deliverables/{}/lab/evidence.json", asset)));
    Ok(out)
}

/// `lab.experiment`：Agent 侧的单入口——一次把「画像 → 分支树 → 返工 → 有限元 → 混合 → 证据链」串完。
///
/// 面向模型调用：只回紧凑结论（每关过没过 + 关键数值 + 超限项 + 文件路径），
/// 不带云图/曲线数组，避免一次工具结果把上下文塞满；要细节再单独调 lab.fea / lab.mix。
pub fn experiment(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let cells = lab::num_arg(args, "cells", 8.0).clamp(4.0, 12.0) as usize;
    let mix_cells = lab::num_arg(args, "mix_cells", 6.0).clamp(3.0, 10.0) as usize;
    let wall = lab::num_arg(args, "wall_cells", 0.0).max(0.0).round() as usize;
    let ribs = lab::num_arg(args, "ribs", 0.0).clamp(0.0, 4.0).round() as usize;
    let max_attempts = lab::num_arg(args, "max_attempts", 6.0).clamp(1.0, 12.0) as usize;
    let material = lab::arg(args, "material").unwrap_or("aluminum6061").to_string();

    let mut steps: Vec<Json> = Vec::new();
    let mut files = Json::obj();
    let mut violations: Vec<Json> = Vec::new();

    // 1) 画像：给了就落成资产覆盖，后面每一步都用同一套环境与阈值
    let mut envp = resolve(root, &asset, args)?;
    if lab::arg(args, "profile").is_some() {
        let mut pa: HashMap<String, String> = HashMap::new();
        pa.insert("action".into(), "save".into());
        pa.insert("asset".into(), asset.clone());
        pa.insert("profile".into(), envp.id.clone());
        profile(root, &pa)?;
        envp = resolve(root, &asset, args)?;
    }
    let mut s0 = Json::obj();
    s0.set("step", Json::Str("profile".into()));
    s0.set("ok", Json::Bool(true));
    s0.set("detail", Json::Str(format!(
        "{}（{}），风速 {} m/s、雨 {} mm/h、环温 {} ℃、振动 {} g、安全系数 ≥{}",
        envp.name, envp.id, envp.wind_ms, envp.rain_mm_h, envp.ambient_c, envp.vib_g, envp.safety
    )));
    steps.push(s0);

    // 2) 分支树：缺省按画像生成，已有就沿用
    let mut s1 = Json::obj();
    s1.set("step", Json::Str("spec".into()));
    match lab::ensure_spec(root, &asset, scale) {
        Ok(sp) => {
            let power = sp
                .get("fixed")
                .and_then(|f| f.get("fea"))
                .and_then(|f| f.get("power_w"))
                .and_then(|x| x.as_f64())
                .unwrap_or(envp.power_w);
            s1.set("ok", Json::Bool(true));
            s1.set("detail", Json::Str(format!(
                "定强工况与判据就绪；有限元过载与热耗取自分支树（{:.0} W）",
                power
            )));
        }
        Err(e) => {
            s1.set("ok", Json::Bool(false));
            s1.set("detail", Json::Str(e.message.clone()));
        }
    }
    steps.push(s1);

    // 3) 自动返工：只在「材料 × 结构（壳厚/加强筋/缓冲）」里找解
    let mut s2 = Json::obj();
    s2.set("step", Json::Str("rework".into()));
    let mut ia: HashMap<String, String> = HashMap::new();
    ia.insert("asset".into(), asset.clone());
    ia.insert("cells".into(), cells.to_string());
    ia.insert("max_attempts".into(), max_attempts.to_string());
    let mut final_wall = wall;
    let mut final_ribs = ribs;
    let mut final_mat = material.clone();
    let mut final_mass = 0.0f64;
    match lab::iterate(root, &ia) {
        Ok(r) => {
            let ok = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            final_mat = r.get("final_material").and_then(|x| x.as_str()).unwrap_or(&material).to_string();
            final_wall = r.get("final_wall_cells").and_then(|x| x.as_f64()).unwrap_or(wall as f64) as usize;
            final_ribs = r.get("final_ribs").and_then(|x| x.as_f64()).unwrap_or(ribs as f64) as usize;
            final_mass = r.get("final_mass_kg").and_then(|x| x.as_f64()).unwrap_or(0.0);
            s2.set("ok", Json::Bool(ok));
            s2.set("detail", Json::Str(format!(
                "{} 次尝试后定在 {} / 壳 {} 层 / 筋 {} 条 / {:.3} kg（预算 {}）",
                r.get("attempts").and_then(|x| x.as_f64()).unwrap_or(0.0),
                final_mat, final_wall, final_ribs, final_mass,
                r.get("mass_budget_kg").and_then(|x| x.as_f64()).unwrap_or(0.0)
            )));
            files.set("rework", Json::Str(format!("deliverables/{}/lab/rework.json", asset)));
        }
        Err(e) => {
            s2.set("ok", Json::Bool(false));
            s2.set("detail", Json::Str(format!("返工失败: {}", e.message)));
        }
    }
    steps.push(s2);

    // 4) 有限元：六向包络 + 屈曲 + 疲劳，过载取分支树里的定强值
    let spec = lab::ensure_spec(root, &asset, scale).unwrap_or_else(|_| Json::obj());
    let fixed = spec.get("fixed").cloned().unwrap_or_else(Json::obj);
    let accel_g = fixed
        .get("fea")
        .and_then(|f| f.get("accel_g"))
        .and_then(|x| x.as_f64())
        .unwrap_or(100.0);
    let power_w = fixed
        .get("fea")
        .and_then(|f| f.get("power_w"))
        .and_then(|x| x.as_f64())
        .unwrap_or(envp.power_w);
    let ambient_c = fixed
        .get("fea")
        .and_then(|f| f.get("ambient_c"))
        .and_then(|x| x.as_f64())
        .unwrap_or(envp.ambient_c);

    let mut s3 = Json::obj();
    s3.set("step", Json::Str("fea".into()));
    let mut fa: HashMap<String, String> = HashMap::new();
    fa.insert("asset".into(), asset.clone());
    fa.insert("material".into(), final_mat.clone());
    fa.insert("cells".into(), cells.to_string());
    fa.insert("wall_cells".into(), final_wall.to_string());
    fa.insert("ribs".into(), final_ribs.to_string());
    fa.insert("accel_g".into(), accel_g.to_string());
    fa.insert("load_dirs".into(), "+x,-x,+y,-y,+z,-z".into());
    fa.insert("power_w".into(), power_w.to_string());
    fa.insert("ambient_c".into(), ambient_c.to_string());
    if final_mass > 0.0 {
        fa.insert("mass_kg".into(), final_mass.to_string());
    }
    let mut fea_summary = Json::obj();
    match fea::run(root, &fa) {
        Ok(r) => {
            let ok = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            if let Some(v) = r.get("violations").and_then(|x| x.as_arr()) {
                violations.extend(v.iter().cloned());
            }
            if let Some(s) = r.get("summary") {
                for k in [
                    "max_stress_mpa",
                    "safety_factor",
                    "first_freq_hz",
                    "buckling_margin",
                    "fatigue_life_h",
                    "load_dir",
                    "mesh_delta_pct",
                ] {
                    if let Some(x) = s.get(k) {
                        fea_summary.set(k, x.clone());
                    }
                }
            }
            s3.set("ok", Json::Bool(ok));
            s3.set("detail", Json::Str(format!(
                "控制方向 {}，应力 {} MPa，安全系数 {}，一阶 {} Hz，屈曲 {}，疲劳 {} h",
                fea_summary.get("load_dir").and_then(|x| x.as_str()).unwrap_or("?"),
                fea_summary.get("max_stress_mpa").and_then(|x| x.as_f64()).unwrap_or(0.0),
                fea_summary.get("safety_factor").and_then(|x| x.as_f64()).unwrap_or(0.0),
                fea_summary.get("first_freq_hz").and_then(|x| x.as_f64()).unwrap_or(0.0),
                fea_summary.get("buckling_margin").and_then(|x| x.as_f64()).unwrap_or(0.0),
                fea_summary.get("fatigue_life_h").and_then(|x| x.as_f64()).unwrap_or(0.0),
            )));
            files.set("fea", Json::Str(format!("deliverables/{}/lab/fea.json", asset)));
        }
        Err(e) => {
            s3.set("ok", Json::Bool(false));
            s3.set("detail", Json::Str(format!("有限元失败: {}", e.message)));
        }
    }
    steps.push(s3);

    // 5) 混合环境：风/雨/浸水/温度/振动叠加
    let mut s4 = Json::obj();
    s4.set("step", Json::Str("mix".into()));
    let mut ma: HashMap<String, String> = HashMap::new();
    ma.insert("asset".into(), asset.clone());
    ma.insert("profile".into(), envp.id.clone());
    ma.insert("material".into(), final_mat.clone());
    ma.insert("cells".into(), mix_cells.to_string());
    ma.insert("wall_cells".into(), final_wall.to_string());
    ma.insert("ribs".into(), final_ribs.to_string());
    if final_mass > 0.0 {
        ma.insert("mass_kg".into(), final_mass.to_string());
    }
    let mut mix_summary = Json::obj();
    match mix(root, &ma) {
        Ok(r) => {
            let ok = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            if let Some(v) = r.get("violations").and_then(|x| x.as_arr()) {
                violations.extend(v.iter().cloned());
            }
            if let Some(s) = r.get("summary") {
                for k in [
                    "max_temp_c",
                    "vib_ampl_g",
                    "resonance_ratio",
                    "buoyancy_ratio",
                    "accel_down_g",
                    "safety_factor",
                ] {
                    if let Some(x) = s.get(k) {
                        mix_summary.set(k, x.clone());
                    }
                }
            }
            s4.set("ok", Json::Bool(ok));
            s4.set("detail", Json::Str(format!(
                "合成过载 {} g，最高温 {} ℃，振动放大 {} g（共振比 {}），浮力比 {}",
                mix_summary.get("accel_down_g").and_then(|x| x.as_f64()).unwrap_or(0.0),
                mix_summary.get("max_temp_c").and_then(|x| x.as_f64()).unwrap_or(0.0),
                mix_summary.get("vib_ampl_g").and_then(|x| x.as_f64()).unwrap_or(0.0),
                mix_summary.get("resonance_ratio").and_then(|x| x.as_f64()).unwrap_or(0.0),
                mix_summary.get("buoyancy_ratio").and_then(|x| x.as_f64()).unwrap_or(0.0),
            )));
            files.set("mix", Json::Str(format!("deliverables/{}/lab/mix.json", asset)));
        }
        Err(e) => {
            s4.set("ok", Json::Bool(false));
            s4.set("detail", Json::Str(format!("混合求解失败: {}", e.message)));
        }
    }
    steps.push(s4);

    // 5b) 多刚体装配静力（PC-15）：有装配图/Model Graph 才跑，没有则跳过不阻塞旧资产
    let mut s4b = Json::obj();
    s4b.set("step", Json::Str("assembly".into()));
    let mut asm_advice: Vec<Json> = Vec::new();
    let mut asm_summary = Json::obj();
    let asm_asset_dir = root.join("deliverables").join(&asset);
    let has_asm_graph = asm_asset_dir.join("assembly").join("graph.json").is_file()
        || asm_asset_dir.join("model.graph.json").is_file();
    if !has_asm_graph {
        s4b.set("ok", Json::Bool(true));
        s4b.set("skipped", Json::Bool(true));
        s4b.set(
            "detail",
            Json::Str("未提供装配图（assembly/graph.json / model.graph.json），跳过装配静力".into()),
        );
    } else {
        let mut aa: HashMap<String, String> = HashMap::new();
        aa.insert("asset".into(), asset.clone());
        // 返工变量：预紧 / 螺栓等级 / 规格（不改载荷、温差等固定工况）
        aa.insert("rework".into(), "1".into());
        match crate::assembly_solver::run(root, &aa) {
            Ok(r) => {
                let ok = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
                if let Some(vs) = r.get("violations").and_then(|x| x.as_arr()) {
                    for v in vs {
                        let mut nv = v.clone();
                        let k = nv.get("key").and_then(|x| x.as_str()).unwrap_or("assembly").to_string();
                        nv.set("key", Json::Str(format!("assembly.{}", k)));
                        if nv.get("label").is_none() {
                            nv.set("label", Json::Str(k));
                        }
                        if nv.get("unit").is_none() {
                            nv.set("unit", Json::Str(String::new()));
                        }
                        if nv.get("op").is_none() {
                            nv.set("op", Json::Str("<=".into()));
                        }
                        violations.push(nv);
                    }
                }
                if let Some(adv) = r.get("advice").and_then(|x| x.as_arr()) {
                    asm_advice.extend(adv.iter().cloned());
                }
                if let Some(s) = r.get("summary") {
                    asm_summary = s.clone();
                }
                s4b.set("ok", Json::Bool(ok));
                s4b.set("detail", Json::Str(format!(
                    "{}；逐件 {} / 逐接头 {}；预紧利用率 {}，最小滑移裕度 {}",
                    r.get("conclusion").and_then(|x| x.as_str()).unwrap_or(""),
                    asm_summary.get("parts").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    asm_summary.get("joints").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    asm_summary.get("max_bolt_utilization").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    asm_summary.get("min_slip_margin").and_then(|x| x.as_f64()).unwrap_or(0.0),
                )));
                files.set("assembly", Json::Str(format!("deliverables/{}/lab/assembly.json", asset)));
            }
            Err(e) => {
                s4b.set("ok", Json::Bool(false));
                s4b.set("detail", Json::Str(format!("装配静力失败: {}", e.message)));
            }
        }
    }
    steps.push(s4b);

    // 6) 证据链
    let mut s5 = Json::obj();
    s5.set("step", Json::Str("evidence".into()));
    let mut ea: HashMap<String, String> = HashMap::new();
    ea.insert("asset".into(), asset.clone());
    let mut ev_pass = false;
    match evidence(root, &ea) {
        Ok(r) => {
            ev_pass = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            s5.set("ok", Json::Bool(ev_pass));
            s5.set("detail", Json::Str(format!(
                "{}/{} 项就绪，缺口：{}",
                r.get("checked").and_then(|x| x.as_f64()).unwrap_or(0.0),
                r.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0),
                r.get("missing")
                    .and_then(|x| x.as_arr())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect::<Vec<_>>().join("、"))
                    .unwrap_or_default()
            )));
            files.set("evidence", Json::Str(format!("deliverables/{}/lab/evidence.json", asset)));
        }
        Err(e) => {
            s5.set("ok", Json::Bool(false));
            s5.set("detail", Json::Str(format!("证据链失败: {}", e.message)));
        }
    }
    steps.push(s5);
    files.set("spec", Json::Str(format!("deliverables/{}/spec/lab.json", asset)));

    let pass = steps
        .iter()
        .all(|s| s.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    let verdict = if pass {
        "整条物理链路通过：画像 → 定强 → 返工 → 有限元 → 混合环境 → 装配静力 → 证据链".to_string()
    } else {
        "未通过：看 steps 里 ok=false 的那一步与 violations 的 key".to_string()
    };

    // 结论回灌：写进分支树 meta 与 lab/conclusion.json，
    // 这样 Agent 下次读 asset.get / lab.spec 就能看到「这玩意儿验过没有、卡在哪」。
    let ts = now_ts();
    let mut sp = lab::ensure_spec(root, &asset, scale).unwrap_or_else(|_| Json::obj());
    if let Some(meta) = sp.get("meta").cloned() {
        let mut m = meta;
        let mut ex = Json::obj();
        ex.set("pass", Json::Bool(pass));
        ex.set("profile", Json::Str(envp.id.clone()));
        ex.set("at", Json::Num(ts));
        ex.set("verdict", Json::Str(verdict.clone()));
        ex.set("violation_count", Json::Num(violations.len() as f64));
        m.set("last_experiment", ex);
        m.set("updated_at", Json::Num(ts));
        sp.set("meta", m);
        let mut sa: HashMap<String, String> = HashMap::new();
        sa.insert("asset".into(), asset.clone());
        sa.insert("action".into(), "save".into());
        sa.insert("spec_json".into(), sp.to_compact());
        let _ = lab::spec(root, &sa);
    }

    let mut con = Json::obj();
    con.set("asset", Json::Str(asset.clone()));
    con.set("profile", Json::Str(envp.id.clone()));
    con.set("profile_name", Json::Str(envp.name.clone()));
    con.set("pass", Json::Bool(pass));
    con.set("verdict", Json::Str(verdict.clone()));
    con.set("at", Json::Num(ts));
    con.set("steps", Json::Arr(steps.clone()));
    con.set("violation_count", Json::Num(violations.len() as f64));
    let cdir = root.join("deliverables").join(&asset).join(lab::DIR);
    if fs::create_dir_all(&cdir).is_ok() {
        let _ = fs::write(cdir.join("conclusion.json"), con.to_pretty());
        files.set(
            "conclusion",
            Json::Str(format!("deliverables/{}/lab/conclusion.json", asset)),
        );
    }

    let mut summary = Json::obj();
    summary.set("profile", Json::Str(envp.id.clone()));
    summary.set("profile_name", Json::Str(envp.name.clone()));
    summary.set("material", Json::Str(final_mat));
    summary.set("wall_cells", Json::Num(final_wall as f64));
    summary.set("ribs", Json::Num(final_ribs as f64));
    summary.set("mass_kg", Json::Num(rnd(final_mass)));
    summary.set("fea", fea_summary);
    summary.set("mix", mix_summary);
    summary.set("assembly", asm_summary);
    summary.set("violation_count", Json::Num(violations.len() as f64));

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset));
    out.set("solver", Json::Str(format!("{}+{}+{}", lab::SOLVER, fea::SOLVER, SOLVER)));
    out.set("pass", Json::Bool(pass));
    out.set("steps", Json::Arr(steps));
    out.set("summary", summary);
    let (mut adv, line) = advice(&violations, &envp.name);
    // 装配静力的改法建议（预紧/等级/规格/接触面积等）追加到总建议里
    for a in asm_advice {
        adv.push(a);
    }
    out.set("violations", Json::Arr(violations));
    out.set("advice", Json::Arr(adv));
    out.set("conclusion", Json::Str(line));
    out.set("files", files);
    out.set("verdict", Json::Str(verdict));
    Ok(out)
}

/* ------------------------------ 人话结论 ------------------------------ */

/// 把超限判据翻成「哪里超了 + 改什么」，给 Agent 直接说给用户听。
pub fn advice(rows: &[Json], profile_name: &str) -> (Vec<Json>, String) {
    let mut out: Vec<Json> = Vec::new();
    for r in rows.iter() {
        if r.get("pass").and_then(|x| x.as_bool()).unwrap_or(true) {
            continue;
        }
        let key = r.get("key").and_then(|x| x.as_str()).unwrap_or("");
        let actual = r.get("actual").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let limit = r.get("limit").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let unit = r.get("unit").and_then(|x| x.as_str()).unwrap_or("");
        let op = r.get("op").and_then(|x| x.as_str()).unwrap_or("<=");
        let label = r.get("label").and_then(|x| x.as_str()).unwrap_or(key);
        // 装配静力违例的专用建议已在 lab.assembly 的 advice 里给出，此处不重复生成
        if key.starts_with("assembly.") {
            continue;
        }
        let (what, action) = match key {
            "safety_factor" => (
                format!("应力超了：安全系数只有 {:.2}，要求 ≥{:.2}", actual, limit),
                "加壁厚 / 加加强筋 / 换比强度更高的材料".to_string(),
            ),
            "max_temp_c" => (
                format!("温度超了 {:.0} ℃：实际 {} ℃，上限 {} ℃", actual - limit, actual, limit),
                "加散热面积或风道、降功耗、换耐温更高的材料".to_string(),
            ),
            "max_defl_mm" => (
                format!("变形超了：{:.2} mm，上限 {:.2} mm", actual, limit),
                "加壁厚或加筋提高刚度，缩短悬臂长度".to_string(),
            ),
            "vib_ampl_g" => (
                format!("振动放大到 {:.2} g，上限 {:.2} g", actual, limit),
                "把一阶频率挪开激励频率：改壁厚/加筋改刚度，或加减振垫".to_string(),
            ),
            "buckling_margin" => (
                format!("屈曲裕度只有 {:.2}，要求 ≥{:.2}", actual, limit),
                "加竖向加强筋把板格分小，或加壁厚".to_string(),
            ),
            "fatigue_life_h" => (
                format!("疲劳寿命 {:.0} h，要求 ≥{:.0} h", actual, limit),
                "降应力幅（加厚/改材料）或减少循环次数".to_string(),
            ),
            "wind_drift_mm" => (
                format!("风载偏移 {:.2} mm，上限 {:.2} mm", actual, limit),
                "提高侧向刚度或加大固定截面".to_string(),
            ),
            "net_gravity_g" => (
                format!("浮力过大，净重力只剩 {:.2} g", actual),
                "加配重或减小排水体积，避免上浮失控".to_string(),
            ),
            _ => (
                format!("{} 实际 {:.2}{}，要求 {} {:.2}{}", label, actual, unit, op, limit, unit),
                "按该项判据调整材料或结构后重跑".to_string(),
            ),
        };
        let mut o = Json::obj();
        o.set("key", Json::Str(key.into()));
        o.set("what", Json::Str(what));
        o.set("action", Json::Str(action));
        out.push(o);
    }
    let line = if out.is_empty() {
        format!("{} 条件下各项判据全部通过", profile_name)
    } else {
        format!(
            "{} 条件下有 {} 项不合规：{}",
            profile_name,
            out.len(),
            out.iter()
                .filter_map(|o| o.get("what").and_then(|x| x.as_str()).map(|s| s.to_string()))
                .collect::<Vec<_>>()
                .join("；")
        )
    };
    (out, line)
}

/* --------------------------- 无几何快速估算 --------------------------- */

/// 只给尺寸和材料就能跑的量级估算：不需要资产目录，不写文件，只读。
///
/// 用途：用户还在「想要一个结构」的阶段、几何还没建出来时，先给量级判断，
/// 避免为了跑一次数就得先出模型。口径与 lab.mix 同一套公式，只是质量由体积×实体率估。
pub fn estimate(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let env = env_from_args(args)?;
    let material_id = lab::arg(args, "material").unwrap_or("aluminum6061").to_string();
    let mat = lab::find_mat(&material_id)
        .ok_or_else(|| err("not_found", format!("没有材料 {}", material_id)))?;
    // 尺寸：size_m="0.2,0.3,0.1"（米）优先，其次 sx/sy/sz
    let size = match lab::arg(args, "size_m") {
        Some(s) => {
            let v: Vec<f64> = s
                .split(|c| c == ',' || c == 'x' || c == 'X' || c == ' ')
                .filter_map(|x| x.trim().parse::<f64>().ok())
                .collect();
            if v.len() < 3 {
                return Err(err("usage", "size_m 要三个数，如 0.2,0.3,0.1（单位米）"));
            }
            [v[0], v[1], v[2]]
        }
        None => [
            lab::num_arg(args, "sx", 0.2),
            lab::num_arg(args, "sy", 0.2),
            lab::num_arg(args, "sz", 0.1),
        ],
    };
    let sx = size[0].max(1e-3);
    let sy = size[1].max(1e-3);
    let sz = size[2].max(1e-3);
    let cells = lab::num_arg(args, "cells", 6.0).clamp(3.0, 12.0) as usize;
    let wall = lab::num_arg(args, "wall_cells", 1.0).max(0.0).round() as usize;
    let ribs = lab::num_arg(args, "ribs", 0.0).clamp(0.0, 4.0).round() as usize;

    let e_pa = mat.e_gpa * 1e9;
    let g = fea::build_ex(cells, cells, cells, sx, sy, sz, wall, ribs, e_pa, mat.nu, mat.k_wmk);
    let solidity = fea::solidity_ex(cells, wall, ribs);
    let vol_bbox = sx * sy * sz;
    let vol_solid = g.solid_cells as f64 * g.hx * g.hy * g.hz;
    let given_mass = lab::num_arg(args, "mass_kg", 0.0);
    let mass_kg = if given_mass > 0.0 {
        given_mass
    } else {
        mat.rho * vol_bbox * solidity
    };
    let rho_eff = mass_kg / vol_solid.max(1e-12);

    let rho_air = air_density(env.altitude_m, env.ambient_c);
    let submerge_ratio = (env.submerge_m / sz).clamp(0.0, 1.0);
    let submerged = submerge_ratio > 1e-3;
    let v_gust = env.wind_ms * env.gust;
    let a_front = sy * sz;
    let f_wind = if submerged {
        0.0
    } else {
        0.5 * rho_air * v_gust * v_gust * env.cd * a_front
    };
    let vol_mat = mass_kg / mat.rho.max(1.0);
    let f_buoy = if submerged {
        RHO_W * G0 * vol_mat * submerge_ratio
    } else {
        0.0
    };
    let f_current = if submerged {
        0.5 * RHO_W * env.current_ms * env.current_ms * env.cd * a_front
    } else {
        0.0
    };

    let v_conv = if submerged { env.current_ms } else { v_gust };
    let h_eff = h_conv(v_conv, submerged);
    let (t_ss, _faces, _r) = fea::thermal(&g, mat.k_wmk, env.power_w, h_eff, env.ambient_c);
    let t_span = (mat.t_max_c - 25.0).max(1.0);
    let t_ratio = ((t_ss - 25.0) / t_span).clamp(0.0, 1.0);
    let strength_t = mat.strength_mpa * (1.0 - 0.30 * t_ratio);
    // 工艺各向异性 + 环境老化折减（与 lab.mix 同一口径）
    let orient = lab::arg(args, "print_orientation").unwrap_or("isotropic");
    let print_factor = match orient {
        "flat" | "xy" => 1.0,
        "45" => 0.85,
        "vertical" | "z" => 0.60,
        _ => 1.0,
    };
    let aging_years = lab::num_arg(args, "aging_years", 2.0).max(0.0);
    let aging_factor = (1.0 - 0.010 * aging_years).clamp(0.55, 1.0);
    let strength_t = strength_t * aging_factor * print_factor;

    let f1 = fea::first_mode(&g, rho_eff, 5);
    let zeta = 0.03;    let ratio = if f1 > 1e-6 { env.vib_hz / f1 } else { 0.0 };
    let denom = (1.0 - ratio * ratio).powi(2) + (2.0 * zeta * ratio).powi(2);
    let q = if denom > 1e-9 { (1.0 / denom.sqrt()).min(25.0) } else { 25.0 };
    let vib_ampl_g = env.vib_g * q;

    let a_x = (f_wind + f_current) / (mass_kg * G0);
    let a_down = 1.0 - f_buoy / (mass_kg * G0) + vib_ampl_g;
    let ux = fea::unit_disp(&g, rho_eff, 0);
    let uz = fea::unit_disp(&g, rho_eff, 2);
    let mut u = vec![0.0f64; g.nfree];
    for i in 0..g.nfree {
        u[i] = a_x * ux.get(i).copied().unwrap_or(0.0) + a_down * uz.get(i).copied().unwrap_or(0.0);
    }
    let (max_vm, max_defl, _vm) = fea::stress_of(&g, &u);
    let safety = if max_vm > 0.0 {
        (strength_t * 1e6 / max_vm).min(999.0)
    } else {
        999.0
    };
    let t_wall = if g.wall > 0 {
        g.wall as f64 * (g.hx + g.hy + g.hz) / 3.0
    } else {
        0.0
    };
    let b_panel = sy.min(sz) / (g.ribs as f64 + 1.0);
    let buck = fea::buckling_margin(e_pa, mat.nu, t_wall, b_panel, max_vm);
    let fatigue_life = fea::fatigue_life_h(max_vm, strength_t * 1e6, 8.0, env.cycles_per_h);

    // 跌落量级：由画像的跌落高度换算触地过载（缓冲 4 ms）
    let v_imp = (2.0 * G0 * env.drop_h.max(0.0)).sqrt();
    let drop_accel_g = if env.drop_h > 0.0 {
        (1.35 * v_imp / 0.004 / G0).min(999.0)
    } else {
        0.0
    };

    let mut rows: Vec<Json> = vec![
        mk_crit("safety_factor", "安全系数", "", ">=", env.safety),
        mk_crit("max_temp_c", "最高温度", "℃", "<=", env.temp_limit_c),
        mk_crit("vib_ampl_g", "振动放大过载", "g", "<=", env.vib_limit_g),
        mk_crit(
            "max_defl_mm",
            "风载偏移",
            "mm",
            "<=",
            (sx.max(sy).max(sz) * 1000.0 * 0.02).max(1.0),
        ),
        mk_crit("buckling_margin", "屈曲裕度", "", ">=", 1.5),
        mk_crit("fatigue_life_h", "疲劳寿命", "h", ">=", 1000.0),
        mk_crit("drop_accel_g", "跌落过载（4 ms 缓冲）", "g", "<=", 200.0),
    ];
    if submerged {
        rows.push(mk_crit("net_gravity_g", "净重力（正=会下沉）", "g", ">=", 0.05));
    }
    let net_gravity_g = 1.0 - f_buoy / (mass_kg * G0);
    let mut crit: Vec<Json> = Vec::new();
    let mut pass = true;
    for c in rows.iter() {
        let key = c.get("key").and_then(|x| x.as_str()).unwrap_or("");
        let op = c.get("op").and_then(|x| x.as_str()).unwrap_or("<=");
        let limit = c.get("value").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let actual = match key {
            "safety_factor" => safety,
            "max_temp_c" => t_ss,
            "vib_ampl_g" => vib_ampl_g,
            "max_defl_mm" => max_defl * 1000.0,
            "buckling_margin" => buck,
            "fatigue_life_h" => fatigue_life,
            "drop_accel_g" => drop_accel_g,
            "net_gravity_g" => net_gravity_g,
            _ => 0.0,
        };
        let ok = judge(op, actual, limit);
        if !ok {
            pass = false;
        }
        let mut o = c.clone();
        o.set("limit", Json::Num(rnd(limit)));
        o.set("actual", Json::Num(rnd(actual)));
        o.set("pass", Json::Bool(ok));
        crit.push(o);
    }
    let (adv, line) = advice(&crit, &env.name);

    let mut summary = Json::obj();
    summary.set("mode", Json::Str("estimate".into()));
    summary.set("profile", Json::Str(env.id.clone()));
    summary.set("profile_name", Json::Str(env.name.clone()));
    summary.set("material", Json::Str(mat.id.into()));
    summary.set(
        "size_m",
        Json::Arr(vec![Json::Num(rnd(sx)), Json::Num(rnd(sy)), Json::Num(rnd(sz))]),
    );
    summary.set("solidity", Json::Num(rnd(solidity)));
    summary.set("mass_kg", Json::Num(rnd(mass_kg)));
    summary.set("max_stress_mpa", Json::Num(rnd(max_vm / 1e6)));
    summary.set("strength_mpa_t", Json::Num(rnd(strength_t)));
    summary.set("safety_factor", Json::Num(rnd(safety)));
    summary.set("max_temp_c", Json::Num(rnd(t_ss)));
    summary.set("first_freq_hz", Json::Num(rnd(f1)));
    summary.set("resonance_ratio", Json::Num(rnd(ratio)));
    summary.set("vib_ampl_g", Json::Num(rnd(vib_ampl_g)));
    summary.set("buckling_margin", Json::Num(rnd(buck)));
    summary.set("fatigue_life_h", Json::Num(rnd(fatigue_life)));
    summary.set("drop_accel_g", Json::Num(rnd(drop_accel_g)));
    summary.set("wind_gust_ms", Json::Num(rnd(v_gust)));
    summary.set("buoyancy_ratio", Json::Num(rnd(f_buoy / (mass_kg * G0))));

    let mut out = Json::obj();
    out.set("solver", Json::Str(format!("{}+fea", SOLVER)));
    out.set("mode", Json::Str("estimate".into()));
    // 这是「先给用户一个量级预判」，不是交付结论：几何照样要建，建完必须跑 lab.experiment
    out.set("preview", Json::Bool(true));
    out.set("requires_geometry", Json::Bool(true));
    out.set("deliverable", Json::Bool(false));
    out.set("pass", Json::Bool(pass));
    out.set("summary", summary);
    out.set("criteria", Json::Arr(crit));
    out.set("advice", Json::Arr(adv));
    out.set("conclusion", Json::Str(line));
    out.set(
        "verdict",
        Json::Str(if pass {
            "量级预判（非结论）：按这套尺寸/材料/画像大概率扛得住，接着建几何并跑 lab.experiment 才能定".into()
        } else {
            "量级预判（非结论）：按这套尺寸/材料大概率撑不住，先按 advice 调尺寸/壁厚/材料，再建几何跑 lab.experiment".into()
        }),
    );
    out.set(
        "next",
        Json::Str("立即继续建模：把几何建进 deliverables/<name>/ → 跑 lab.experiment（或 physics.verify 技能）拿到正式结论；estimate 永远不能当成交付".into()),
    );
    out.set(
        "limits",
        Json::Str("无几何估算：用包围盒×实体率当质量、体素实体当截面，只用于先给用户一个量级预判，不能替代几何与 lab.experiment".into()),
    );
    Ok(out)
}

/// 只按参数取画像（不读资产），给无几何估算用。
pub fn env_from_args(args: &HashMap<String, String>) -> Result<Env, ToolError> {
    let id = lab::arg(args, "profile").unwrap_or("auto-part");
    let p = find_profile(id)
        .ok_or_else(|| err("not_found", format!("没有画像 {}", id)))?;
    let mut e = Env::from_profile(p);
    e.apply_args(args);
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_density_drops_with_altitude_and_rises_with_cold() {
        let sea = air_density(0.0, 15.0);
        let high = air_density(3000.0, 15.0);
        assert!(sea > high, "{} 应大于 {}", sea, high);
        let cold = air_density(0.0, -20.0);
        assert!(cold > sea, "低温空气密度应更大");
        assert!((sea - 1.225).abs() < 0.02, "海平面 15℃ 应接近 1.225，实为 {}", sea);
    }

    #[test]
    fn profiles_have_distinct_positioning() {
        assert!(PROFILES.len() >= 5);
        for p in PROFILES.iter() {
            assert!(p.safety >= 1.0);
            assert!(p.temp_limit_c > p.ambient_c, "{} 的判据温度要高于环境温度", p.id);
            assert!(p.vib_limit_g > 0.0);
        }
        // 户外固定必须比手持允许更大的风
        let fixed = find_profile("outdoor-fixed").unwrap();
        let hand = find_profile("handheld").unwrap();
        assert!(fixed.wind_ms > hand.wind_ms);
    }

    #[test]
    fn water_case_gets_buoyancy_and_no_wind() {
        let v = find_profile("underwater").unwrap();
        assert!(v.submerge_m > 0.0);
        assert_eq!(v.wind_ms, 0.0);
        let e = Env::from_profile(v);
        assert!(e.current_ms > 0.0);
    }

    #[test]
    fn h_conv_higher_in_water() {
        assert!(h_conv(1.0, true) > h_conv(1.0, false) * 5.0);
        assert!(h_conv(10.0, false) > h_conv(0.0, false));
    }
}
