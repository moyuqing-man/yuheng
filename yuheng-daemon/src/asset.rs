//! 资产（asset）：`deliverables/<name>/` 是一个可交付资产包。
//!
//! 这套约定与领域无关，任何产物（整机、零件、场景、角色）都能按它落盘，
//! 前端只读这些文件，不猜目录结构、不拼路径。
//!
//! ```text
//! deliverables/<name>/
//!   asset.json            必需，元数据 {name, subject_type, stats, parts:[…]}
//!   *.glb                 可选，整体网格；*_assembled.glb = 装配态，*_exploded.glb = 分解态
//!   meshes.js             可选，window.YUHENG_MESHES = {meshes:{<id>:{p:[…],i:[…]}}}
//!   step_validate.json    可选，{assembly:{parts:[{name,…}]}}，给 meshes 里的件配名字
//!   selfcheck.json        可选，自检结论（几何/物理/工艺）
//! ```
//!
//! `asset.list` 只列真的有 asset.json 的目录；`asset.get` 把上面这些文件
//! 解析成前端可直接 fetch 的相对路径，缺哪个就返回 null，由前端降级。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::fsutil::mtime_secs;
use crate::json::{self, Json};

/// 资产根目录（相对项目根）。
pub const DIR: &str = "deliverables";
/// `meshes.js` 约定的全局变量名。
pub const MESHES_GLOBAL: &str = "YUHENG_MESHES";

fn s(o: &Json, key: &str) -> String {
    o.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

#[allow(dead_code)]
fn n(o: &Json, key: &str) -> f64 {
    o.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

/// 资产名只允许一级目录名，挡掉 `..`、盘符与路径分隔符。
fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

fn read_meta(dir: &Path) -> Option<Json> {
    let txt = fs::read_to_string(dir.join("asset.json")).ok()?;
    json::parse(&txt).ok()
}

fn file_bytes(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

#[derive(Clone)]
struct Glb {
    file: String,
    bytes: u64,
}

/// 扫一个资产目录里的 glb：`*_exploded*` 归分解态，`*_assembled*` 归装配态，
/// 其余第一个不带 exploded 的当主网格。
fn scan_glb(dir: &Path) -> (Vec<Glb>, Option<Glb>, Option<Glb>) {
    let mut all: Vec<Glb> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if !name.to_lowercase().ends_with(".glb") {
                continue;
            }
            let bytes = file_bytes(&p);
            all.push(Glb { file: name, bytes });
        }
    }
    all.sort_by(|a, b| a.file.cmp(&b.file));
    let is_exp = |f: &str| f.to_lowercase().contains("exploded");
    let expl = all.iter().find(|g| is_exp(&g.file)).cloned();
    let main = all
        .iter()
        .find(|g| g.file.to_lowercase().contains("assembled") && !is_exp(&g.file))
        .or_else(|| all.iter().find(|g| !is_exp(&g.file)))
        .cloned();
    (all, main, expl)
}

fn glb_json(name: &str, g: &Glb) -> Json {
    let mut o = Json::obj();
    o.set("file", Json::Str(g.file.clone()));
    o.set("path", Json::Str(format!("{}/{}/{}", DIR, name, g.file)));
    o.set("bytes", Json::Num(g.bytes as f64));
    o
}

fn rel(name: &str, file: &str) -> String {
    format!("{}/{}/{}", DIR, name, file)
}

/// 元数据精简：只回前端要用的字段，parts 保留与 `model.asset` 相同的口径。
fn meta_json(meta: &Json) -> Json {
    let mut out = Json::obj();
    for key in ["name", "subject_type", "meta", "stats"] {
        if let Some(v) = meta.get(key) {
            out.set(key, v.clone());
        }
    }
    let mut parts = Vec::new();
    if let Some(list) = meta.get("parts").and_then(|p| p.as_arr()) {
        for p in list {
            let mut o = Json::obj();
            for key in [
                "id",
                "label",
                "level",
                "parent",
                "material",
                "transform",
                "mesh_stats",
                "tags",
            ] {
                if let Some(x) = p.get(key) {
                    o.set(key, x.clone());
                }
            }
            parts.push(o);
        }
    }
    let count = parts.len() as f64;
    out.set("part_count", Json::Num(count));
    out.set("parts", Json::Arr(parts));
    out
}

/// 数据源候选：先项目自身 `deliverables/`，缺失时回退 `fixtures/demo/deliverables/`。
fn asset_bases(root: &Path) -> Vec<(PathBuf, &'static str)> {
    vec![
        (root.join(DIR), "deliverables"),
        (root.join("fixtures").join("demo").join(DIR), "fixtures/demo"),
    ]
}

/// 列资产：只回有 `asset.json` 的目录，有主网格的排前面，其次按修改时间倒序。
pub fn list(root: &Path) -> Result<Json, ToolError> {
    let mut rows: Vec<Json> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (base, source) in asset_bases(root) {
        if !base.is_dir() {
            continue;
        }
        let rd = fs::read_dir(&base).map_err(|e| ToolError::new("io", format!("列目录失败: {}", e)))?;
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if !valid_name(&name) || seen.contains(&name) {
                continue;
            }
            let meta = match read_meta(&p) {
                Some(m) => m,
                None => continue,
            };
            seen.push(name.clone());
            let (glb, main, _) = scan_glb(&p);
            let mut o = Json::obj();
            o.set("name", Json::Str(name.clone()));
            o.set("dir", Json::Str(format!("{}/{}", DIR, name)));
            o.set("source", Json::Str(source.to_string()));
            o.set("subject_type", Json::Str(s(&meta, "subject_type")));
            o.set(
                "title",
                Json::Str({
                    let t = s(&meta, "name");
                    if t.is_empty() {
                        name.clone()
                    } else {
                        t
                    }
                }),
            );
            let parts = meta
                .get("parts")
                .and_then(|x| x.as_arr())
                .map(|x| x.len() as f64)
                .unwrap_or(0.0);
            o.set("part_count", Json::Num(parts));
            o.set("glb_count", Json::Num(glb.len() as f64));
            o.set("glb_main", Json::Bool(main.is_some()));
            if let Some(m) = &main {
                o.set("main_file", Json::Str(m.file.clone()));
            }
            o.set(
                "meshes_js",
                Json::Bool(p.join("meshes.js").is_file()),
            );
            o.set(
                "bytes",
                Json::Num(dir_files(&p).iter().map(|f| file_bytes(f)).sum::<u64>() as f64),
            );
            o.set("mtime", Json::Num(mtime_secs(&fs::metadata(&p).map_err(|e| {
                ToolError::new("io", format!("读元信息失败: {}", e))
            })?)));
            rows.push(o);
        }
    }
    // 有主网格的先出；再按 mtime 新的排前面
    rows.sort_by(|a, b| {
        let am = a.get("glb_main").and_then(|v| v.as_bool()).unwrap_or(false);
        let bm = b.get("glb_main").and_then(|v| v.as_bool()).unwrap_or(false);
        bm.cmp(&am).then_with(|| {
            let at = a.get("mtime").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let bt = b.get("mtime").and_then(|v| v.as_f64()).unwrap_or(0.0);
            bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    let mut o = Json::obj();
    o.set("total", Json::Num(rows.len() as f64));
    o.set("dir", Json::Str(DIR.to_string()));
    o.set("assets", Json::Arr(rows));
    Ok(o)
}

/// 读一个资产：元数据 + glb 列表 + 可选的 meshes.js / step_validate.json。
///
/// 顶层字段与插件工具 `model.asset` 兼容（name / subject_type / meta / stats /
/// part_count / parts），所以老调用方不用改；多出来的都是路径字段。
pub fn get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = args
        .get("name")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| ToolError::new("usage", "缺少 name（deliverables/<name>）"))?;
    if !valid_name(name) {
        return Err(ToolError::new("path", "name 只能是一级目录名，不能带路径"));
    }
    let mut found: Option<(PathBuf, &'static str)> = None;
    for (base, source) in asset_bases(root) {
        let cand = base.join(name);
        if cand.is_dir() {
            found = Some((cand, source));
            break;
        }
    }
    let (dir, source) = found.ok_or_else(|| {
        ToolError::new(
            "not_found",
            format!("没有资产目录 {}/{}", DIR, name),
        )
    })?;
    let meta = read_meta(&dir);
    let (glb, main, expl) = scan_glb(&dir);

    let mut o = Json::obj();
    o.set("name", Json::Str(name.to_string()));
    o.set("dir", Json::Str(format!("{}/{}", DIR, name)));
    o.set("source", Json::Str(source.to_string()));
    if let Some(m) = &meta {
        let meta_out = meta_json(m);
        // 目录名才是调用名；asset.json 里的 name 只作为展示标题
        let title = s(m, "name");
        o.set(
            "title",
            Json::Str(if title.is_empty() {
                name.to_string()
            } else {
                title
            }),
        );
        for key in ["subject_type", "meta", "stats"] {
            if let Some(v) = meta_out.get(key) {
                o.set(key, v.clone());
            }
        }
        if let Some(v) = meta_out.get("part_count") {
            o.set("part_count", v.clone());
        }
        if let Some(v) = meta_out.get("parts") {
            o.set("parts", v.clone());
        }
    } else {
        o.set("title", Json::Str(name.to_string()));
        o.set("part_count", Json::Num(0.0));
        o.set("parts", Json::Arr(Vec::new()));
    }

    o.set(
        "glb",
        Json::Arr(glb.iter().map(|g| glb_json(name, g)).collect()),
    );
    o.set(
        "glb_main",
        match &main {
            Some(g) => glb_json(name, g),
            None => Json::Null,
        },
    );
    o.set(
        "glb_exploded",
        match &expl {
            Some(g) => glb_json(name, g),
            None => Json::Null,
        },
    );

    let meshes_js = dir.join("meshes.js");
    o.set(
        "meshes_js",
        if meshes_js.is_file() {
            Json::Str(rel(name, "meshes.js"))
        } else {
            Json::Null
        },
    );
    // 旧资产 meshes.js 可能仍写旧全局名：按文件内容探测，保证旧数据能打开（读端兼容）。
    o.set(
        "meshes_global",
        Json::Str(if meshes_js.is_file() {
            crate::legacy::detect_meshes_global(&meshes_js).to_string()
        } else {
            MESHES_GLOBAL.to_string()
        }),
    );

    let step_path = dir.join("step_validate.json");
    o.set(
        "step_validate",
        if step_path.is_file() {
            Json::Str(rel(name, "step_validate.json"))
        } else {
            Json::Null
        },
    );
    // PC-29 工程可视化数据源：零件级应力云图（hotspots.json）与进阶判据（lab/advanced.json）
    o.set(
        "hotspots",
        if dir.join("analysis").join("hotspots.json").is_file() {
            Json::Str(rel(name, "analysis/hotspots.json"))
        } else {
            Json::Null
        },
    );
    o.set(
        "advanced",
        if dir.join("lab").join("advanced.json").is_file() {
            Json::Str(rel(name, "lab/advanced.json"))
        } else {
            Json::Null
        },
    );
    o.set(
        "selfcheck",
        if dir.join("selfcheck.json").is_file() {
            Json::Str(rel(name, "selfcheck.json"))
        } else {
            Json::Null
        },
    );
    o.set("files", Json::Num(dir_files(&dir).len() as f64));
    // 实验结论摘要：前端验证台直接显示，不用再各自拼四条路径
    o.set("lab", crate::env::attach(root, name));
    Ok(o)
}

fn dir_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            if ent.path().is_file() {
                out.push(ent.path());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "yuheng-asset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(base.join(DIR).join("widget")).unwrap();
        fs::write(
            base.join(DIR).join("widget").join("asset.json"),
            r#"{"name":"widget","subject_type":"artifact","stats":{"parts":2},"parts":[{"id":"P1","label":"壳"},{"id":"P2"}]}"#,
        )
        .unwrap();
        fs::write(base.join(DIR).join("widget").join("widget_assembled.glb"), b"glb").unwrap();
        fs::write(base.join(DIR).join("widget").join("widget_exploded.glb"), b"glb2").unwrap();
        fs::write(base.join(DIR).join("widget").join("meshes.js"), b"window.YUHENG_MESHES={meshes:{}}").unwrap();
        fs::create_dir_all(base.join(DIR).join("empty")).unwrap();
        base
    }

    #[test]
    fn list_skips_dirs_without_asset_json() {
        let root = tmp_root();
        let v = list(&root).unwrap();
        assert_eq!(n(&v, "total"), 1.0);
        let a = v.get("assets").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(s(&a[0], "name"), "widget");
        assert_eq!(a[0].get("glb_main").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(s(&a[0], "main_file"), "widget_assembled.glb");
    }

    #[test]
    fn get_resolves_main_exploded_and_side_files() {
        let root = tmp_root();
        let mut args = HashMap::new();
        args.insert("name".to_string(), "widget".to_string());
        let v = get(&root, &args).unwrap();
        assert_eq!(s(&v, "dir"), "deliverables/widget");
        assert_eq!(n(&v, "part_count"), 2.0);
        let main = v.get("glb_main").unwrap();
        assert_eq!(s(main, "file"), "widget_assembled.glb");
        assert_eq!(s(main, "path"), "deliverables/widget/widget_assembled.glb");
        let expl = v.get("glb_exploded").unwrap();
        assert_eq!(s(expl, "file"), "widget_exploded.glb");
        assert_eq!(s(&v, "meshes_js"), "deliverables/widget/meshes.js");
        assert_eq!(s(&v, "meshes_global"), MESHES_GLOBAL);
    }

    #[test]
    fn get_rejects_escape_and_missing() {
        let root = tmp_root();
        let mut args = HashMap::new();
        args.insert("name".to_string(), "../etc".to_string());
        assert!(get(&root, &args).is_err());
        args.insert("name".to_string(), "nope".to_string());
        assert!(get(&root, &args).is_err());
    }
}
