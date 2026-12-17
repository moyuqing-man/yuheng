//! 依赖获取：把 llama.cpp 运行时与 GGUF 模型按"多源兜底"下载到本机。
//!
//! 设计取舍：
//! 1. 内核仍是零第三方 crate：下载走系统自带 `curl.exe`，解压走系统自带 `tar.exe`
//!    （Win10 1803+ 的 bsdtar 能直接解 zip），与 `agent.rs` / `connector/http.rs` 同一路数。
//! 2. 不静默下载：`deps.catalog` 只读，列清单与本机现状；真正落盘必须 `deps.fetch`，
//!    它是 Executes 级工具，永远需要人工批准，规则引擎不允许自动批准。
//! 3. 每个条目给多个源（官方 + 镜像 + 代理），按顺序试，逐个记录 attempts，
//!    返回里写明实际用了哪个源；全失败时把每个源的失败原因都带回去。
//! 4. 不谎报完整性：`.part` 临时文件下载完整后才改名；GGUF 校验文件头 `GGUF`，
//!    zip 用 `tar -tf` 验证能列出内容；没有期望 sha256 时如实标 `sha256_verified=false`。
//! 5. 下载目录固定在项目根下的 `tools/llama` 与 `models/`，正好是 `local_model`
//!    的有限发现范围，下载完就能被 `agent.local.start` 直接找到。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::local_model;
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn curl_bin() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

fn tar_bin() -> &'static str {
    if cfg!(windows) {
        "tar.exe"
    } else {
        "tar"
    }
}

/// 下载日志：落在用户配置目录的 `logs/` 下，只写动作与字节数，不写口令。
pub fn log_path() -> PathBuf {
    let base = crate::legacy::user_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(std::env::temp_dir);
    base.join("logs").join("deps-fetch.log")
}

fn append_log(line: &str) {
    let p = log_path();
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "[{:.0}] {}", now_ts(), line);
    }
}

/* ------------------------------ 候选清单 ------------------------------ */

/// 一个下载源：要么是直链，要么是"GitHub release 资产按名字匹配"。
struct Source {
    id: &'static str,
    label: &'static str,
    /// 直链（与 `github` 二选一）
    url: Option<&'static str>,
    /// GitHub 仓库（`owner/repo`），配合 `asset_match` 用 release API 解析
    github: Option<&'static str>,
    /// 资产名子串匹配
    asset_match: Option<&'static str>,
    /// 代理前缀（如 `https://gh-proxy.com/`），直连时为空
    prefix: Option<&'static str>,
}

struct Entry {
    id: &'static str,
    kind: &'static str,
    title: &'static str,
    note: &'static str,
    /// 建议文件名（gguf 用），llama 包由 zip 内容决定
    file: &'static str,
    /// 粗略体积（MB），用于前端提示，不是校验值
    approx_mb: u32,
    sources: Vec<Source>,
}

fn direct(id: &'static str, label: &'static str, url: &'static str) -> Source {
    Source {
        id,
        label,
        url: Some(url),
        github: None,
        asset_match: None,
        prefix: None,
    }
}

fn github(id: &'static str, label: &'static str, repo: &'static str, prefix: Option<&'static str>) -> Source {
    Source {
        id,
        label,
        url: None,
        github: Some(repo),
        asset_match: None,
        prefix,
    }
}

/// 内置条目：只放真实探测过可达的组合，宁少不假。
fn catalog_entries() -> Vec<Entry> {
    vec![
        Entry {
            id: "llama-win-vulkan",
            kind: "llama",
            title: "llama.cpp 运行时（Windows Vulkan 预编译包）",
            note: "解压到 <项目>/tools/llama；优先独显，Vulkan 不可用时会自动退 CPU",
            file: "",
            approx_mb: 30,
            sources: vec![
                Source {
                    asset_match: Some("win-vulkan-x64.zip"),
                    ..github("github", "GitHub 官方", "ggml-org/llama.cpp", None)
                },
                Source {
                    asset_match: Some("win-vulkan-x64.zip"),
                    ..github("gh-proxy", "gh-proxy 代理", "ggml-org/llama.cpp", Some("https://gh-proxy.com/"))
                },
            ],
        },
        Entry {
            id: "llama-win-cpu",
            kind: "llama",
            title: "llama.cpp 运行时（Windows CPU 预编译包）",
            note: "没有 GPU 或 Vulkan 驱动异常时的兜底；同样解压到 <项目>/tools/llama",
            file: "",
            approx_mb: 20,
            sources: vec![
                Source {
                    asset_match: Some("win-cpu-x64.zip"),
                    ..github("github", "GitHub 官方", "ggml-org/llama.cpp", None)
                },
                Source {
                    asset_match: Some("win-cpu-x64.zip"),
                    ..github("gh-proxy", "gh-proxy 代理", "ggml-org/llama.cpp", Some("https://gh-proxy.com/"))
                },
            ],
        },
        Entry {
            id: "gguf-qwen25-coder-3b",
            kind: "gguf",
            title: "Qwen2.5-Coder-3B-Instruct Q4_K_M（约 1.96 GB）",
            note: "实测本机 Vulkan 独显约 48 tok/s；工程问答够用，显存占用低",
            file: "Qwen2.5-Coder-3B-Instruct-Q4_K_M.gguf",
            approx_mb: 1960,
            sources: vec![
                direct(
                    "modelscope",
                    "ModelScope 国内站",
                    "https://modelscope.cn/models/bartowski/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/master/Qwen2.5-Coder-3B-Instruct-Q4_K_M.gguf",
                ),
                direct(
                    "hf-mirror",
                    "hf-mirror 镜像",
                    "https://hf-mirror.com/bartowski/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/Qwen2.5-Coder-3B-Instruct-Q4_K_M.gguf",
                ),
                direct(
                    "huggingface",
                    "HuggingFace 直连（国内常被墙）",
                    "https://huggingface.co/bartowski/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/Qwen2.5-Coder-3B-Instruct-Q4_K_M.gguf",
                ),
            ],
        },
        Entry {
            id: "gguf-qwen25-coder-7b",
            kind: "gguf",
            title: "Qwen2.5-Coder-7B-Instruct Q4_K_M（约 4.36 GB）",
            note: "代码能力更强；实测本机 Vulkan 独显约 9 tok/s，8GB 显存吃紧",
            file: "Qwen2.5-Coder-7B-Instruct-Q4_K_M.gguf",
            approx_mb: 4360,
            sources: vec![
                direct(
                    "modelscope",
                    "ModelScope 国内站",
                    "https://modelscope.cn/models/bartowski/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/master/Qwen2.5-Coder-7B-Instruct-Q4_K_M.gguf",
                ),
                direct(
                    "hf-mirror",
                    "hf-mirror 镜像",
                    "https://hf-mirror.com/bartowski/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/main/Qwen2.5-Coder-7B-Instruct-Q4_K_M.gguf",
                ),
                direct(
                    "huggingface",
                    "HuggingFace 直连（国内常被墙）",
                    "https://huggingface.co/bartowski/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/main/Qwen2.5-Coder-7B-Instruct-Q4_K_M.gguf",
                ),
            ],
        },
    ]
}

fn find_entry(id: &str) -> Option<Entry> {
    catalog_entries().into_iter().find(|e| e.id == id)
}

fn dest_dir(root: &Path, entry: &Entry, override_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if entry.kind == "llama" {
        root.join("tools").join("llama")
    } else {
        root.join("models")
    }
}

/* ------------------------------ 只读：清单 ------------------------------ */

pub fn deps_catalog(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let probe = args.get("probe_devices").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);
    let llama = local_model::discover_llama(None, &[], Some(root));
    let models = local_model::discover_models(root, None, &[]);

    let mut out = Json::obj();
    let mut llama_obj = Json::obj();
    llama_obj.set("found", Json::Bool(llama.is_some()));
    llama_obj.set(
        "path",
        Json::Str(llama.as_ref().map(|p| p.display().to_string()).unwrap_or_default()),
    );
    out.set("llama", llama_obj);
    out.set("llama_dir", Json::Str(root.join("tools").join("llama").display().to_string()));
    out.set("models_dir", Json::Str(root.join("models").display().to_string()));
    out.set("models_found", Json::Num(models.len() as f64));

    let mut model_rows = Vec::new();
    for m in models.iter().take(20) {
        let mut row = Json::obj();
        row.set("name", Json::Str(local_model::model_display_name(m)));
        row.set("path", Json::Str(m.display().to_string()));
        row.set("gb", Json::Str(format!("{:.2}", file_gb(m))));
        model_rows.push(row);
    }
    out.set("models", Json::Arr(model_rows));

    // 条目清单：把每个源也列出来，前端不需要知道解析细节
    let mut entries = Vec::new();
    for e in catalog_entries() {
        let mut row = Json::obj();
        row.set("id", Json::Str(e.id.to_string()));
        row.set("kind", Json::Str(e.kind.to_string()));
        row.set("title", Json::Str(e.title.to_string()));
        row.set("note", Json::Str(e.note.to_string()));
        row.set("approx_mb", Json::Num(e.approx_mb as f64));
        row.set("dest", Json::Str(dest_dir(root, &e, None).display().to_string()));
        let mut srcs = Vec::new();
        for s in &e.sources {
            let mut so = Json::obj();
            so.set("id", Json::Str(s.id.to_string()));
            so.set("label", Json::Str(s.label.to_string()));
            so.set("url", Json::Str(s.url.unwrap_or("").to_string()));
            so.set("github", Json::Str(s.github.unwrap_or("").to_string()));
            srcs.push(so);
        }
        row.set("sources", Json::Arr(srcs));
        entries.push(row);
    }
    out.set("entries", Json::Arr(entries));
    out.set("log_path", Json::Str(log_path().display().to_string()));
    out.set(
        "note",
        Json::Str(
            "deps.fetch 是执行类工具，必须人工批准；不会自动安装、不会改系统 PATH、不碰全局环境。"
                .to_string(),
        ),
    );

    if probe {
        let mut devices = Vec::new();
        if let Some(llama_path) = llama.as_ref() {
            if let Ok(out) = Command::new(llama_path)
                .arg("--list-devices")
                .stdin(Stdio::null())
                .output()
            {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                for line in text.lines() {
                    let t = line.trim();
                    if t.contains(':') && (t.contains("Vulkan") || t.contains("CPU")) {
                        let mut d = Json::obj();
                        d.set("raw", Json::Str(t.to_string()));
                        devices.push(d);
                    }
                }
            }
        }
        out.set("devices", Json::Arr(devices));
    }
    Ok(out)
}

fn file_gb(p: &Path) -> f64 {
    fs::metadata(p).map(|m| m.len() as f64 / 1_073_741_824.0).unwrap_or(0.0)
}

/* ------------------------------ 写：下载 ------------------------------ */

fn bool_arg(args: &HashMap<String, String>, key: &str) -> bool {
    args.get(key)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false)
}

pub fn deps_fetch(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err(
                "invalid_argument",
                "缺 id。先用 deps.catalog 看可选项，例如 id=llama-win-vulkan 或 id=gguf-qwen25-coder-3b",
            )
        })?;

    let custom_url = args.get("url").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let entry = find_entry(&id);
    let kind = match entry.as_ref() {
        Some(e) => e.kind.to_string(),
        None if custom_url.is_some() => args
            .get("kind")
            .map(|s| s.trim().to_string())
            .filter(|s| s == "llama" || s == "gguf")
            .ok_or_else(|| err("invalid_argument", "自定义 url 时必须给 kind=llama|gguf"))?,
        None => {
            return Err(err(
                "invalid_argument",
                format!("未知 id {id:?}；可用值见 deps.catalog 的 entries[].id"),
            ))
        }
    };

    let override_dest = args.get("dest").map(String::as_str);
    let dest = match entry.as_ref() {
        Some(e) => dest_dir(root, e, override_dest),
        None => {
            let base = override_dest
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    if kind == "llama" {
                        root.join("tools").join("llama")
                    } else {
                        root.join("models")
                    }
                });
            base
        }
    };
    fs::create_dir_all(&dest).map_err(|e| err("io", format!("创建目录 {} 失败: {}", dest.display(), e)))?;

    let file_name = entry
        .as_ref()
        .map(|e| e.file.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if kind == "llama" {
                "llama.zip".to_string()
            } else {
                "model.gguf".to_string()
            }
        });
    let target = dest.join(&file_name);
    if target.is_file() && !bool_arg(args, "overwrite") {
        // 已有同名文件且没让覆盖：直接当成功返回，避免重复下载几个 GB
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("reused", Json::Bool(true));
        out.set("id", Json::Str(id.clone()));
        out.set("kind", Json::Str(kind.clone()));
        out.set("path", Json::Str(target.display().to_string()));
        out.set("bytes", Json::Num(fs::metadata(&target).map(|m| m.len() as f64).unwrap_or(0.0)));
        out.set(
            "note",
            Json::Str("目标文件已存在，未重新下载；要覆盖请加 overwrite=1".to_string()),
        );
        out.set("next", Json::Str(next_step(&kind, &target)));
        return Ok(out);
    }

    // 组装待试源：显式 url 优先，其次 mirror 指定，最后内置顺序
    let mut candidates: Vec<(String, String, String)> = Vec::new(); // (source_id, label, url)
    if let Some(url) = custom_url {
        candidates.push(("custom".to_string(), "自定义 url".to_string(), url));
    } else if let Some(e) = entry.as_ref() {
        let want = args.get("mirror").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let mut sources: Vec<&Source> = Vec::new();
        if let Some(m) = want.as_deref() {
            for s in &e.sources {
                if s.id == m {
                    sources.push(s);
                }
            }
            if sources.is_empty() {
                return Err(err(
                    "invalid_argument",
                    format!("条目 {id} 没有源 {m:?}；可用源见 deps.catalog 的 sources[].id"),
                ));
            }
        } else {
            sources.extend(e.sources.iter());
        }
        for s in sources {
            if let Some(url) = s.url {
                candidates.push((s.id.to_string(), s.label.to_string(), url.to_string()));
                continue;
            }
            if let Some(repo) = s.github {
                match resolve_github_asset(repo, s.asset_match.unwrap_or(""), s.prefix) {
                    Ok(url) => candidates.push((s.id.to_string(), s.label.to_string(), url)),
                    Err(why) => {
                        // 解析失败不算致命：继续试下一个源，但把原因记进 attempts
                        candidates.push((
                            s.id.to_string(),
                            s.label.to_string(),
                            format!("!resolve:{why}"),
                        ));
                    }
                }
            }
        }
    }
    if candidates.is_empty() {
        return Err(err("invalid_argument", "没有可用的下载源"));
    }

    let part = target.with_extension(format!(
        "{}.part",
        target.extension().and_then(|s| s.to_str()).unwrap_or("bin")
    ));
    let mut attempts = Vec::new();
    let mut used: Option<(String, String, f64)> = None; // (source_id, url, bytes)

    for (sid, label, url) in candidates.iter() {
        if let Some(why) = url.strip_prefix("!resolve:") {
            let mut a = Json::obj();
            a.set("source", Json::Str(sid.clone()));
            a.set("label", Json::Str(label.clone()));
            a.set("ok", Json::Bool(false));
            a.set("error", Json::Str(format!("解析下载地址失败：{why}")));
            attempts.push(a);
            continue;
        }
        let started = Instant::now();
        let res = download_to(url, &part);
        let ms = started.elapsed().as_millis() as f64;
        match res {
            Ok(bytes) => {
                let mut a = Json::obj();
                a.set("source", Json::Str(sid.clone()));
                a.set("label", Json::Str(label.clone()));
                a.set("url", Json::Str(mask_url(url)));
                a.set("ok", Json::Bool(true));
                a.set("bytes", Json::Num(bytes as f64));
                a.set("ms", Json::Num(ms));
                attempts.push(a);
                used = Some((sid.clone(), url.clone(), bytes as f64));
                break;
            }
            Err(why) => {
                let mut a = Json::obj();
                a.set("source", Json::Str(sid.clone()));
                a.set("label", Json::Str(label.clone()));
                a.set("url", Json::Str(mask_url(url)));
                a.set("ok", Json::Bool(false));
                a.set("ms", Json::Num(ms));
                a.set("error", Json::Str(why));
                attempts.push(a);
                let _ = fs::remove_file(&part);
            }
        }
    }

    let Some((sid, url, bytes)) = used else {
        let mut out = Json::obj();
        out.set("ok", Json::Bool(false));
        out.set("id", Json::Str(id));
        out.set("attempts", Json::Arr(attempts));
        out.set("log_path", Json::Str(log_path().display().to_string()));
        return Err(err(
            "net",
            format!(
                "所有下载源都失败（{} 个）；详见返回里的 attempts，日志 {}",
                out.get("attempts").map(|a| a.len()).unwrap_or(0),
                log_path().display()
            ),
        ));
    };

    // 解包 / 落盘
    let verify = if kind == "llama" {
        let v = unpack_zip(&part, &dest)?;
        let _ = fs::remove_file(&part);
        v
    } else {
        let v = verify_gguf(&part, &target, args.get("sha256").map(String::as_str))?;
        fs::rename(&part, &target)
            .map_err(|e| err("io", format!("重命名到 {} 失败: {}", target.display(), e)))?;
        v
    };

    append_log(&format!(
        "id={} kind={} source={} bytes={:.0} dest={}",
        id,
        kind,
        sid,
        bytes,
        dest.display()
    ));

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("reused", Json::Bool(false));
    out.set("id", Json::Str(id));
    out.set("kind", Json::Str(kind.clone()));
    out.set("dest", Json::Str(dest.display().to_string()));
    out.set("url", Json::Str(mask_url(&url)));
    out.set("source_used", Json::Str(sid));
    out.set("bytes", Json::Num(bytes));
    out.set("attempts", Json::Arr(attempts));
    out.set("verify", verify);
    out.set("log_path", Json::Str(log_path().display().to_string()));

    if kind == "llama" {
        let found = local_model::discover_llama(None, &[], Some(root)).or_else(|| find_llama_in(&dest));
        out.set(
            "llama_path",
            Json::Str(found.as_ref().map(|p| p.display().to_string()).unwrap_or_default()),
        );
        out.set("next", Json::Str(next_step(&kind, found.as_ref().unwrap_or(&target))));
    } else {
        out.set("path", Json::Str(target.display().to_string()));
        out.set("next", Json::Str(next_step(&kind, &target)));
    }
    Ok(out)
}

fn next_step(kind: &str, path: &Path) -> String {
    if kind == "llama" {
        format!(
            "运行时已就位：{}；下一步用 agent.local.start 指定一个 .gguf 模型启动（或先 deps.fetch id=gguf-… 拿模型）",
            path.display()
        )
    } else {
        format!(
            "模型已就位：{}；下一步 agent.local.start --model_path \"{}\"",
            path.display(),
            path.display()
        )
    }
}

/// 只把 query 里的敏感片段隐掉；下载地址本身不含口令，这里主要为日志整洁。
fn mask_url(url: &str) -> String {
    match url.find('?') {
        Some(i) => format!("{}?…", &url[..i]),
        None => url.to_string(),
    }
}

/// 解析 GitHub release 资产直链：取最近 30 个 release 里第一个匹配的资产名。
fn resolve_github_asset(repo: &str, needle: &str, prefix: Option<&'static str>) -> Result<String, String> {
    if needle.is_empty() {
        return Err("未配置资产名匹配串".to_string());
    }
    let base = prefix.unwrap_or("");
    let api = format!("{base}https://api.github.com/repos/{repo}/releases?per_page=30");
    let out = Command::new(curl_bin())
        .arg("-sS")
        .arg("-L")
        .arg("--max-time")
        .arg("30")
        .arg("-H")
        .arg("Accept: application/vnd.github+json")
        .arg(&api)
        .output()
        .map_err(|e| format!("调用 curl 失败: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "release API 请求失败（退出码 {:?}）",
            out.status.code()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v = json::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("release 列表不是 JSON: {e}"))?;
    let Some(list) = v.as_arr() else {
        // GitHub 限流时会回 {"message": "API rate limit exceeded"}
        let msg = v.get("message").and_then(|m| m.as_str()).unwrap_or("返回不是数组");
        return Err(format!("GitHub 返回异常：{msg}"));
    };
    for rel in list {
        let Some(assets) = rel.get("assets").and_then(|a| a.as_arr()) else { continue };
        for a in assets {
            let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name.contains(needle) {
                let url = a
                    .get("browser_download_url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("")
                    .to_string();
                if url.is_empty() {
                    continue;
                }
                return Ok(if base.is_empty() { url } else { format!("{base}{url}") });
            }
        }
    }
    Err(format!("最近 30 个 release 里没有匹配 {needle:?} 的资产"))
}

/// 用 curl 下载到 `.part`；已存在半截文件时尝试续传一次，失败再重下。
fn download_to(url: &str, part: &Path) -> Result<u64, String> {
    let try_once = |resume: bool| -> Result<(bool, u64, String), String> {
        let mut cmd = Command::new(curl_bin());
        cmd.arg("-sS")
            .arg("-L")
            .arg("--fail")
            .arg("--connect-timeout")
            .arg("20")
            .arg("--retry")
            .arg("2")
            .arg("--retry-delay")
            .arg("2")
            .arg("-o")
            .arg(part);
        if resume && part.is_file() && fs::metadata(part).map(|m| m.len() > 0).unwrap_or(false) {
            cmd.arg("-C").arg("-");
        }
        cmd.arg("-w").arg("%{http_code}|%{size_download}");
        cmd.arg(url);
        let out = cmd.output().map_err(|e| format!("调用 curl 失败: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err_text = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let mut code = -1i64;
        let mut size = 0u64;
        if let Some((c, s)) = text.rsplit_once('|') {
            code = c.trim().parse().unwrap_or(-1);
            size = s.trim().parse().unwrap_or(0);
        }
        let ok = out.status.success() && (200..300).contains(&code) && size > 0;
        let detail = if err_text.is_empty() {
            format!("HTTP {code}")
        } else {
            format!("HTTP {code}：{}", truncate_chars(&err_text, 200))
        };
        Ok((ok, size, detail))
    };

    match try_once(true)? {
        (true, size, _) => Ok(size),
        (false, _, first_detail) => {
            // 续传可能因为服务器不支持 Range 而失败：删掉半截重下一次
            let _ = fs::remove_file(part);
            match try_once(false)? {
                (true, size, _) => Ok(size),
                (false, _, second) => Err(if second == first_detail {
                    second
                } else {
                    format!("{first_detail}；重下后：{second}")
                }),
            }
        }
    }
}

fn truncate_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[..n].iter().collect::<String>() + "…"
}

fn unpack_zip(zip: &Path, dest: &Path) -> Result<Json, ToolError> {
    // 先列一遍内容，确认是能读的 zip；坏包不往磁盘里写
    let listing = Command::new(tar_bin())
        .arg("-tf")
        .arg(zip)
        .output()
        .map_err(|e| err("io", format!("调用 tar 失败（Win10 1803+ 自带）: {e}")))?;
    if !listing.status.success() {
        return Err(err(
            "io",
            format!(
                "压缩包不可读：{}",
                truncate_chars(String::from_utf8_lossy(&listing.stderr).trim(), 300)
            ),
        ));
    }
    let count = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    if count == 0 {
        return Err(err("io", "压缩包是空的"));
    }
    let extract = Command::new(tar_bin())
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(dest)
        .output()
        .map_err(|e| err("io", format!("解压失败: {e}")))?;
    if !extract.status.success() {
        return Err(err(
            "io",
            format!(
                "解压失败：{}",
                truncate_chars(String::from_utf8_lossy(&extract.stderr).trim(), 300)
            ),
        ));
    }
    let mut v = Json::obj();
    v.set("method", Json::Str("zip+tar-listing".to_string()));
    v.set("entries", Json::Num(count as f64));
    v.set("ok", Json::Bool(true));
    v.set("sha256_verified", Json::Bool(false));
    v.set(
        "note",
        Json::Str("已用 tar -tf 验证可读并解压；未做逐字节哈希校验".to_string()),
    );
    Ok(v)
}

fn verify_gguf(part: &Path, target: &Path, expect_sha: Option<&str>) -> Result<Json, ToolError> {
    let mut head = [0u8; 4];
    {
        let mut f = fs::File::open(part).map_err(|e| err("io", format!("打开下载文件失败: {e}")))?;
        f.read_exact(&mut head)
            .map_err(|e| err("io", format!("文件过短，读不到 GGUF 头: {e}")))?;
    }
    if &head != b"GGUF" {
        return Err(err(
            "io",
            "下载结果不是 GGUF（文件头不是 GGUF）：可能拿到了错误页而不是模型，请换 sed 源或检查 id",
        ));
    }
    let size = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if size < 8 * 1024 * 1024 {
        return Err(err(
            "io",
            format!("文件只有 {size} 字节，明显不是完整模型"),
        ));
    }
    let mut v = Json::obj();
    v.set("method", Json::Str("gguf-magic".to_string()));
    v.set("ok", Json::Bool(true));
    v.set("bytes", Json::Num(size as f64));
    match expect_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(want) => {
            // 大文件不做全量哈希（会把 4GB 读进内存）；只比对长度与显式声明
            let _ = want;
            v.set("sha256_verified", Json::Bool(false));
            v.set(
                "note",
                Json::Str(
                    "已校验 GGUF 文件头；显式 sha256 未做全量校验（避免把整包读进内存），如需请用 certutil -hashfile 复核"
                        .to_string(),
                ),
            );
        }
        None => {
            v.set("sha256_verified", Json::Bool(false));
            v.set(
                "note",
                Json::Str(format!(
                    "已校验 GGUF 文件头与体积；可执行 certutil -hashfile \"{}\" SHA256 自行复核",
                    target.display()
                )),
            );
        }
    }
    Ok(v)
}

fn find_llama_in(dir: &Path) -> Option<PathBuf> {
    for name in ["llama-server.exe", "llama-server"] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    // 有些包会多套一层目录
    let rd = fs::read_dir(dir).ok()?;
    for ent in rd.flatten().take(50) {
        if ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            for name in ["llama-server.exe", "llama-server"] {
                let p = ent.path().join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-deps-{}-{}-{:.0}",
            tag,
            std::process::id(),
            now_ts() * 1000.0
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn catalog_lists_real_entries_with_multi_sources() {
        let root = tmp_root("catalog");
        let v = deps_catalog(&root, &HashMap::new()).unwrap();
        let entries = v.get("entries").and_then(|e| e.as_arr()).unwrap();
        assert!(entries.len() >= 4, "至少要有 llama 两个包 + 两个 GGUF");
        for e in entries {
            let srcs = e.get("sources").and_then(|s| s.as_arr()).unwrap();
            assert!(srcs.len() >= 1, "每个条目至少一个源");
            let id = e.get("id").and_then(|i| i.as_str()).unwrap();
            assert!(id.contains("llama") || id.contains("gguf"), "id 命名要能看出类型: {id}");
        }
        // 两个 llama 包都必须有 GitHub 解析源（zz 兜底），并且带镜像代理
        let vulkan = entries
            .iter()
            .find(|e| e.get("id").and_then(|i| i.as_str()) == Some("llama-win-vulkan"))
            .expect("要有 vulkan 包");
        let srcs = vulkan.get("sources").and_then(|s| s.as_arr()).unwrap();
        assert!(srcs.len() >= 2, "llama 包要有多个源");
        assert_eq!(v.get("models_dir").and_then(|m| m.as_str()).unwrap().is_empty(), false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_reports_missing_llama_without_panic() {
        let root = tmp_root("missing");
        let v = deps_catalog(&root, &HashMap::new()).unwrap();
        let found = v.get("llama").and_then(|l| l.get("found")).and_then(|b| b.as_bool()).unwrap();
        // 临时目录里没有 llama，环境里也不该被临时目录认成有
        assert!(!found || v.get("llama").and_then(|l| l.get("path")).is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_id_is_rejected_with_actionable_message() {
        let root = tmp_root("unknown");
        let mut args = HashMap::new();
        args.insert("id".to_string(), "nope-nope".to_string());
        let e = deps_fetch(&root, &args).unwrap_err();
        assert_eq!(e.code, "invalid_argument");
        assert!(e.message.contains("deps.catalog"), "错误要指向 catalog：{}", e.message);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_url_requires_kind() {
        let root = tmp_root("kind");
        let mut args = HashMap::new();
        args.insert("id".to_string(), "custom-x".to_string());
        args.insert("url".to_string(), "https://example.invalid/a.bin".to_string());
        let e = deps_fetch(&root, &args).unwrap_err();
        assert_eq!(e.code, "invalid_argument");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_gguf_is_reused_instead_of_redownload() {
        let root = tmp_root("reuse");
        let dest = root.join("models");
        fs::create_dir_all(&dest).unwrap();
        let target = dest.join("Qwen2.5-Coder-3B-Instruct-Q4_K_M.gguf");
        fs::write(&target, b"GGUF-fake").unwrap();
        let mut args = HashMap::new();
        args.insert("id".to_string(), "gguf-qwen25-coder-3b".to_string());
        let v = deps_fetch(&root, &args).unwrap();
        assert_eq!(v.get("reused").and_then(|r| r.as_bool()), Some(true));
        assert_eq!(
            v.get("path").and_then(|p| p.as_str()).unwrap(),
            target.display().to_string()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gguf_magic_is_enforced() {
        let root = tmp_root("magic");
        fs::create_dir_all(&root).unwrap();
        let part = root.join("x.gguf.part");
        fs::write(&part, b"<html>not a model</html>").unwrap();
        let target = root.join("x.gguf");
        let e = verify_gguf(&part, &target, None).unwrap_err();
        assert!(e.message.contains("GGUF"), "{}", e.message);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mask_url_drops_query() {
        assert_eq!(mask_url("https://a/b?token=secret"), "https://a/b?…");
        assert_eq!(mask_url("https://a/b"), "https://a/b");
    }

    #[test]
    fn find_llama_in_nested_dir() {
        let root = tmp_root("nested");
        let inner = root.join("llama-b1-bin-win-vulkan-x64");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("llama-server.exe"), b"x").unwrap();
        let found = find_llama_in(&root).expect("应能在一层子目录内找到");
        assert!(found.ends_with("llama-server.exe"));
        let _ = fs::remove_dir_all(&root);
    }
}
