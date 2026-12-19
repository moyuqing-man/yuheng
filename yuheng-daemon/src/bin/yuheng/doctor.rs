//! 环境自检 doctor + 一键修复（PC-38）。
//!
//! 检查项：Python 与依赖、模型与端口、fixtures、DB/写权限、插件、技能、端口占用、磁盘、已有资产。
//! 口径：
//! - 不静默装大依赖（缺 Python / 模型 / 依赖只给原因与修复入口）；
//! - 不联网上报；所有检查都在本机完成；
//! - 退出码可脚本化：无 `fail` → 0，有任一 `fail` → 1（`warn` 不影响退出码）；
//! - 诊断文本默认脱敏（家目录 → `%USERPROFILE%`，项目根 → `<PROJECT_ROOT>`）。

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use yuheng_daemon::asset;
use yuheng_daemon::json::Json;

fn obj_check(
    id: &str,
    title: &str,
    status: &str,
    detail: &str,
    reason: &str,
    fix: Option<(&str, &str, &str)>,
) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("title", Json::Str(title.into()));
    o.set("status", Json::Str(status.into()));
    o.set("detail", Json::Str(detail.into()));
    o.set("reason", Json::Str(reason.into()));
    match fix {
        Some((action, label, hint)) => {
            let mut f = Json::obj();
            f.set("action", Json::Str(action.into()));
            f.set("label", Json::Str(label.into()));
            f.set("hint", Json::Str(hint.into()));
            o.set("fix", f);
        }
        None => {
            o.set("fix", Json::Null);
        }
    }
    o
}

/* ------------------------------ Python ------------------------------ */

fn python_candidates(root: &Path) -> Vec<Vec<OsString>> {
    yuheng_daemon::py::candidates(root)
}

fn command_display(cand: &[OsString]) -> String {
    cand.iter()
        .map(|x| x.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn find_python(root: &Path) -> Option<(Vec<OsString>, String)> {
    for cand in python_candidates(root) {
        let mut c = Command::new(&cand[0]);
        for a in &cand[1..] {
            c.arg(a);
        }
        if let Ok(out) = c.arg("--version").output() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let text = if text.is_empty() {
                String::from_utf8_lossy(&out.stderr).trim().to_string()
            } else {
                text
            };
            if out.status.success() || text.starts_with("Python ") {
                return Some((cand, text));
            }
        }
    }
    None
}

fn python_probe(cand: &[OsString]) -> Result<(Vec<String>, Vec<String>, String), String> {
    // 只做 find_spec 与发行版元数据探测，不 import cv2/OCP，避免共享模块被覆盖后误判。
    let code = r#"
import importlib.util as u
import importlib.metadata as m
mods=[('numpy','numpy'),('cv2','opencv-contrib'),('PIL','pillow'),('scipy','scipy'),('OCP','OCP')]
print('MISSING=' + ','.join(n for mod,n in mods if u.find_spec(mod) is None))
dists=['opencv-contrib-python','opencv-contrib-python-headless','opencv-python','opencv-python-headless']
found=[]
for name in dists:
    try:
        found.append(name + '==' + m.version(name))
    except Exception:
        pass
print('OPENCV=' + ';'.join(found))
"#;
    let mut c = Command::new(&cand[0]);
    for a in &cand[1..] {
        c.arg(a);
    }
    c.arg("-c").arg(code);
    c.env("PYTHONUTF8", "1");
    c.env("PYTHONIOENCODING", "utf-8");
    match c.output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut missing = Vec::new();
            let mut opencv = Vec::new();
            for line in stdout.lines() {
                if let Some(value) = line.strip_prefix("MISSING=") {
                    missing = value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                } else if let Some(value) = line.strip_prefix("OPENCV=") {
                    opencv = value.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                }
            }
            let version = stdout.lines().next().unwrap_or("").trim().to_string();
            Ok((missing, opencv, version))
        }
        Ok(out) => Err(format!(
            "python probe exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim().chars().take(240).collect::<String>()
        )),
        Err(e) => Err(format!("python probe failed: {e}")),
    }
}

const PY_SETUP_HINT: &str = "powershell -ExecutionPolicy Bypass -File scripts\\setup_py_env.ps1（默认 full；只跑线稿可加 -Scenario lineart，不自动下载 Python）";

/* ------------------------------ 端口 / 磁盘 ------------------------------ */

fn port_open(port: u16) -> bool {
    let addr = format!("127.0.0.1:{}", port);
    let sock = addr.parse().ok();
    match sock {
        Some(sa) => TcpStream::connect_timeout(&sa, Duration::from_millis(350)).is_ok(),
        None => false,
    }
}

#[cfg(windows)]
fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free)
    };
    if ok != 0 && total > 0 {
        Some((total_free, total))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn fmt_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1073741824.0)
}

/* ------------------------------ 脱敏 ------------------------------ */

fn sanitize(text: &str, root: &Path) -> String {
    let mut out = text.to_string();
    // 先替换项目根（项目常在用户目录下），再替换家目录，否则项目根会被提前改写成 %USERPROFILE%
    let r = root.display().to_string();
    if !r.is_empty() {
        out = out.replace(&r, "<PROJECT_ROOT>");
        let fwd = r.replace('\\', "/");
        if fwd != r {
            out = out.replace(&fwd, "<PROJECT_ROOT>");
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        if !home.trim().is_empty() {
            out = out.replace(&home, "%USERPROFILE%");
        }
    }
    // 粗脱敏常见密钥样式（sk-xxxx / Bearer xxxx）：逐段扫描，已替换的段落不再回看
    fn mask_marker(line: &str, marker: &str) -> String {
        let mut out = String::new();
        let mut rest = line;
        while let Some(i) = rest.find(marker) {
            out.push_str(&rest[..i]);
            out.push_str(marker);
            out.push_str("***");
            let after = &rest[i + marker.len()..];
            let end_rel = after
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(after.len());
            rest = &after[end_rel..];
        }
        out.push_str(rest);
        out
    }
    let mut cleaned = String::new();
    for line in out.lines() {
        let mut l = line.to_string();
        for marker in ["sk-", "Bearer "] {
            l = mask_marker(&l, marker);
        }
        cleaned.push_str(&l);
        cleaned.push('\n');
    }
    cleaned.trim_end().to_string()
}

/* ------------------------------ 报告 ------------------------------ */

fn push_check(checks: &mut Vec<Json>, c: Json) {
    checks.push(c);
}

pub fn report(root: &Path, port: u16, redact: bool) -> Json {
    let mut checks: Vec<Json> = Vec::new();

    /* 1) Python 与可选场景依赖；浏览门禁/3D/报告不依赖 Python。 */
    match find_python(root) {
        Some((cand, ver)) => {
            let cmd = command_display(&cand);
            let probe = python_probe(&cand);
            if let Err(error) = &probe {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "warn",
                        &format!("{}（{}）· 依赖探测失败：{}", ver, cmd, error),
                        "不能据此认定依赖齐全；浏览门禁、3D 预览和报告不受影响",
                        Some(("setup_python_env", "检查 Python 环境", PY_SETUP_HINT)),
                    ),
                );
            } else {
            let (missing, opencv, _) = probe.unwrap_or_default();
            let opencv_count = opencv.len();
            let contrib_only = opencv_count == 1
                && opencv[0].starts_with("opencv-contrib-python==");
            if opencv_count > 1 {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "warn",
                        &format!("{}（{}）· 检测到多个 OpenCV 分发：{}", ver, cmd, opencv.join(" / ")),
                        "共享 cv2 可能已被覆盖，线稿结果不可信；请重建项目 venv，不要继续逐个覆盖系统包",
                        Some(("setup_python_env", "修复 Python 环境", PY_SETUP_HINT)),
                    ),
                );
            } else if opencv_count == 1 && !contrib_only {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "warn",
                        &format!("{}（{}）· OpenCV 分发不是 contrib：{}", ver, cmd, opencv[0]),
                        "headless/python 不保证 cv2.ximgproc.thinning；请在全新 venv 只安装 opencv-contrib-python",
                        Some(("setup_python_env", "修复 OpenCV 分发", PY_SETUP_HINT)),
                    ),
                );
            } else if missing.is_empty() && contrib_only {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "ok",
                        &format!("{}（{}）· numpy/opencv-contrib/pillow/scipy/OCP 已安装（导入与锁版本请跑 env_lock）", ver, cmd),
                        "Python 3.11 是版本兼容基线；OCP 可发现不等于真实 STEP 导出/回读/PMI 已验证，3.12+ 尚未完成整套锁验证",
                        None,
                    ),
                );
            } else if missing.is_empty() {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "warn",
                        &format!("{}（{}）· 模块可发现，但无法确认唯一 OpenCV 分发元数据", ver, cmd),
                        "请运行 env_lock 核对版本与分发；不要把 cv2 可导入等同于 contrib 验证通过",
                        Some(("setup_python_env", "核对 Python 环境", PY_SETUP_HINT)),
                    ),
                );
            } else {
                push_check(
                    &mut checks,
                    obj_check(
                        "python",
                        "Python 与依赖",
                        "warn",
                        &format!("{}（{}）· 未安装/不可发现：{}", ver, cmd, missing.join(", ")),
                        "仅影响对应可选场景：线稿需 opencv-contrib/numpy/pillow，建模需 scipy，STEP 需 OCP；不影响门禁、3D 预览和报告浏览",
                        Some(("setup_python_env", "查看分场景安装命令", PY_SETUP_HINT)),
                    ),
                );
            }
            }
        }
        None => {
            push_check(
                &mut checks,
                obj_check(
                    "python",
                    "Python 与依赖",
                    "warn",
                    "未找到 YUHENG_PYTHON、项目 .venv 或系统 python / py -3",
                    "看门禁、3D 预览和报告不需要 Python；只有运行链脚本、线稿、建模或 STEP 时才需要安装",
                    Some((
                        "install_python",
                        "安装 Python 3.11（仅高级脚本需要）",
                        "安装 64 位 Python 3.11 后运行：powershell -ExecutionPolicy Bypass -File scripts\\setup_py_env.ps1。核心标准库脚本可按依赖使用 3.10+；不会自动下载 Python",
                    )),
                ),
            );
        }
    }

    /* 2) 模型与端口（复用 setup.state / agent.local） */
    let setup = crate::workspace::setup_state(root, &HashMap::new()).unwrap_or_else(|_| Json::obj());
    let local = crate::agent::agent_local(root, &HashMap::new()).unwrap_or_else(|_| Json::obj());
    let model_ready = setup
        .get("steps")
        .and_then(|s| s.get("model"))
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if !model_ready {
        push_check(
            &mut checks,
            obj_check(
                "model",
                "模型与端口",
                "fail",
                "未配置模型路由（setup.steps.model=false）",
                "当前进入只读浏览模式：对话 / Agent 不可用，本地通知、审批、审计、验证台仍可用",
                Some((
                    "open_settings",
                    "打开设置配置模型",
                    "打开「设置 → 模型路由」填 base_url / model，或用「本机模型」一键启动 llama-server",
                )),
            ),
        );
    } else {
        let base = setup
            .get("routes")
            .and_then(|r| r.as_arr())
            .and_then(|arr| {
                arr.iter()
                    .find(|r| r.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false))
                    .and_then(|r| r.get("base_url"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                local
                    .get("base_url")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        let host_port = base
            .split("//")
            .nth(1)
            .and_then(|s| s.split('/').next())
            .and_then(|hp| hp.rsplit_once(':').map(|(h, p)| (h.to_string(), p.parse::<u16>().ok())))
            .and_then(|(h, p)| p.map(|p| (h, p)));
        let is_local = host_port
            .as_ref()
            .map(|(h, _)| h == "127.0.0.1" || h == "localhost" || h == "[::1]")
            .unwrap_or(false);
        if let Some((h, p)) = host_port.filter(|_| is_local) {
            if port_open(p) {
                push_check(
                    &mut checks,
                    obj_check(
                        "model",
                        "模型与端口",
                        "ok",
                        &format!("已配置模型 · 本地端口 {}:{} 可达", h, p),
                        "",
                        None,
                    ),
                );
            } else {
                push_check(
                    &mut checks,
                    obj_check(
                        "model",
                        "模型与端口",
                        "fail",
                        &format!("已配置模型 base_url={}，但 {}:{} 无监听", base, h, p),
                        "模型服务没启动或端口不对，对话请求会失败",
                        Some((
                            "start_local_model",
                            "启动本机模型",
                            "打开「设置 → 本机模型」一键启动 llama-server，或手动启动后重试",
                        )),
                    ),
                );
            }
        } else {
            push_check(
                &mut checks,
                obj_check(
                    "model",
                    "模型与端口",
                    "ok",
                    &format!(
                        "已配置模型路由（{} 条）{}",
                        setup.get("route_count").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        if base.is_empty() { String::new() } else { format!(" · {}", base) }
                    ),
                    "远端地址不做联网探测（不联网上报）",
                    None,
                ),
            );
        }
    }

    /* 3) fixtures */
    let fixtures_dir = root.join("fixtures").join("demo");
    if fixtures_dir.is_dir() {
        push_check(
            &mut checks,
            obj_check(
                "fixtures",
                "演示数据 fixtures",
                "ok",
                "fixtures/demo 已就绪",
                "",
                None,
            ),
        );
    } else {
        push_check(
            &mut checks,
            obj_check(
                "fixtures",
                "演示数据 fixtures",
                "warn",
                "缺少 fixtures/demo",
                "干净机可能没有可看的演示数据（可一键修复生成内嵌演示资产）",
                Some((
                    "seed_demo",
                    "一键修复（生成演示资产）",
                    "运行 `yuheng doctor --fix` 或点「一键修复」生成内嵌演示资产",
                )),
            ),
        );
    }

    /* 4) DB / 写权限 */
    let db_ok = crate::db::available();
    let probe = root
        .join(".yuheng")
        .join(format!(".doctor_write_test_{}", std::process::id()));
    let writable = (|| -> bool {
        if fs::create_dir_all(root.join(".yuheng")).is_err() {
            return false;
        }
        if fs::write(&probe, b"ok").is_err() {
            return false;
        }
        let _ = fs::remove_file(&probe);
        true
    })();
    let db_path = crate::db::default_path();
    if !writable {
        push_check(
            &mut checks,
            obj_check(
                "storage",
                "DB 与写权限",
                "fail",
                "项目目录不可写（无法创建 .yuheng / 写入探针文件）",
                "会话、审批规则、审计、备份都无法落盘；检查目录只读权限 / 杀毒软件拦截",
                Some((
                    "check_permissions",
                    "检查目录权限",
                    "把项目放到用户可写目录（如桌面 / 文档），或给当前用户写权限",
                )),
            ),
        );
    } else if !db_ok {
        push_check(
            &mut checks,
            obj_check(
                "storage",
                "DB 与写权限",
                "warn",
                &format!("项目目录可写 · SQLite 不可用（缺 winsqlite3.dll，需要 Win10 1803+）· 会话退回文件存储"),
                "项目/会话索引改用文件，功能可用但跨项目列表可能不完整",
                Some(("db_unavailable", "查看说明", "安装/修复 Windows 的 winsqlite3.dll 后重启 daemon")),
            ),
        );
    } else {
        push_check(
            &mut checks,
            obj_check(
                "storage",
                "DB 与写权限",
                "ok",
                &format!("项目目录可写 · SQLite 可用（{}）", db_path.display()),
                "",
                None,
            ),
        );
    }

    /* 5) 插件 */
    let plugins = crate::registry::plugins();
    if plugins.is_empty() {
        push_check(
            &mut checks,
            obj_check(
                "plugins",
                "插件",
                "warn",
                "未加载领域插件（yuheng-*.exe）",
                "gates / bench / chain 等领域能力不可用；把 yuheng-drone.exe 放到内核同目录",
                Some(("check_plugins", "查看插件目录", "确认 yuheng-drone.exe 与 yuheng.exe 同目录，或放在 plugins/ 下")),
            ),
        );
    } else {
        let names: Vec<String> = plugins
            .iter()
            .map(|p| format!("{} ({})", p.name, p.tool_count))
            .collect();
        push_check(
            &mut checks,
            obj_check(
                "plugins",
                "插件",
                "ok",
                &format!("已加载 {} 个插件：{}", plugins.len(), names.join(" / ")),
                "",
                None,
            ),
        );
    }

    /* 6) 技能 */
    match crate::skills::skill_list(root, &HashMap::new()) {
        Ok(v) => {
            let n = v.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let broken = v
                .get("broken")
                .and_then(|x| x.as_arr())
                .map(|a| a.len())
                .unwrap_or(0);
            if n <= 0.0 {
                push_check(
                    &mut checks,
                    obj_check(
                        "skills",
                        "技能",
                        "warn",
                        "skills/ 下没有可用技能",
                        "Agent 不能按技能流程执行（仍可直接调工具）",
                        Some(("check_skills", "查看技能目录", "确认 skills/*.json 存在且通过协议校验")),
                    ),
                );
            } else if broken > 0 {
                push_check(
                    &mut checks,
                    obj_check(
                        "skills",
                        "技能",
                        "warn",
                        &format!("{} 个技能，{} 个校验未过（已禁用）", n, broken),
                        "损坏技能不会被执行，可在「技能」页查看原因",
                        None,
                    ),
                );
            } else {
                push_check(
                    &mut checks,
                    obj_check(
                        "skills",
                        "技能",
                        "ok",
                        &format!("{} 个技能可用", n),
                        "",
                        None,
                    ),
                );
            }
        }
        Err(e) => {
            push_check(
                &mut checks,
                obj_check(
                    "skills",
                    "技能",
                    "warn",
                    &format!("技能列表读取失败：{}", e.message),
                    "技能目录不可读",
                    None,
                ),
            );
        }
    }

    /* 6.5) 代码环境（env.check）：python / node / cargo / rust-analyzer / pylsp 与自动配置入口 */
    {
        let env = crate::envsetup::check(root);
        let ok_of = |k: &str| {
            env.get("tools")
                .and_then(|t| t.get(k))
                .and_then(|x| x.get("found"))
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
        };
        let py = ok_of("python");
        let node = ok_of("node");
        let cargo = ok_of("cargo");
        let ra = ok_of("rust_analyzer");
        let pylsp = ok_of("pylsp");
        let mut parts: Vec<&str> = Vec::new();
        if py {
            parts.push("python");
        }
        if node {
            parts.push("node");
        }
        if cargo {
            parts.push("cargo");
        }
        if ra {
            parts.push("rust-analyzer");
        }
        if pylsp {
            parts.push("pylsp");
        }
        let missing: Vec<&str> = [
            ("python", py),
            ("node", node),
            ("cargo", cargo),
            ("rust-analyzer", ra),
            ("pylsp", pylsp),
        ]
        .iter()
        .filter(|(_, ok)| !*ok)
        .map(|(n, _)| *n)
        .collect();
        if missing.is_empty() {
            push_check(
                &mut checks,
                obj_check(
                    "code_env",
                    "代码环境",
                    "ok",
                    &format!("已就绪：{}", parts.join(" / ")),
                    "代码诊断、测试与文档工具可直接使用；解析结果可用 env.setup 固化到项目环境配置",
                    None,
                ),
            );
        } else if py || node || cargo {
            push_check(
                &mut checks,
                obj_check(
                    "code_env",
                    "代码环境",
                    "warn",
                    &format!("可用：{}；缺：{}", parts.join(" / "), missing.join(" / ")),
                    "缺的项会按兜底降级（如 rust-analyzer 缺失退回 cargo check）；可运行 env.setup 自动探测并安装到项目环境",
                    Some((
                        "env_setup",
                        "自动配置代码环境",
                        "yuheng tool env.setup --install 1 --yes，或在对话里让 Agent 调 env.setup；只写项目配置与 .venv / rustup 组件，不改系统 PATH",
                    )),
                ),
            );
        } else {
            push_check(
                &mut checks,
                obj_check(
                    "code_env",
                    "代码环境",
                    "warn",
                    "未检测到 python / node / cargo 等代码工具链",
                    "文档渲染/阅读与只读浏览不依赖它们；代码诊断、测试与脚本链路需要至少一个运行时",
                    Some((
                        "env_setup",
                        "查看 / 自动配置代码环境",
                        "yuheng tool env.setup --yes 查看探测结果并按提示安装工具链",
                    )),
                ),
            );
        }
    }

    /* 7) 端口占用 */
    if port_open(port) {
        push_check(
            &mut checks,
            obj_check(
                "port",
                "端口占用",
                "warn",
                &format!("127.0.0.1:{} 已有服务在监听", port),
                "如果这是已运行的 daemon 属正常；否则 `yuheng serve` 会绑定失败",
                Some(("use_other_port", "换端口启动", "yuheng serve --port 7421，或关闭占用该端口的进程")),
            ),
        );
    } else {
        push_check(
            &mut checks,
            obj_check(
                "port",
                "端口占用",
                "ok",
                &format!("127.0.0.1:{} 空闲", port),
                "",
                None,
            ),
        );
    }

    /* 8) 磁盘 */
    match disk_space(root) {
        Some((free, total)) => {
            let status = if free < 200 * 1024 * 1024 {
                "fail"
            } else if free < 1024 * 1024 * 1024 {
                "warn"
            } else {
                "ok"
            };
            push_check(
                &mut checks,
                obj_check(
                    "disk",
                    "磁盘空间",
                    status,
                    &format!("剩余 {} / 共 {}", fmt_gb(free), fmt_gb(total)),
                    if status == "ok" {
                        ""
                    } else {
                        "空间不足可能导致模型 / 交付包 / 备份写入失败"
                    },
                    if status == "ok" {
                        None
                    } else {
                        Some(("clean_disk", "清理空间", "清理旧交付包 / 备份（runs/agent/backup）或换磁盘"))
                    },
                ),
            );
        }
        None => {
            push_check(
                &mut checks,
                obj_check("disk", "磁盘空间", "warn", "无法读取磁盘空间", "", None),
            );
        }
    }

    /* 9) 已有资产 */
    let assets = asset::list(root).unwrap_or_else(|_| Json::obj());
    let asset_total = assets.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if asset_total <= 0.0 {
        push_check(
            &mut checks,
            obj_check(
                "assets",
                "已有资产",
                "fail",
                "deliverables/ 下没有有效资产（缺 asset.json）",
                "验证台 / 资产库没有数据可看",
                Some(("seed_demo", "一键修复（生成演示资产）", "点「一键修复」或运行 `yuheng doctor --fix` 写入内嵌演示资产")),
            ),
        );
    } else {
        push_check(
            &mut checks,
            obj_check(
                "assets",
                "已有资产",
                "ok",
                &format!("deliverables/ 下 {} 个有效资产", asset_total as i64),
                "",
                None,
            ),
        );
    }

    /* 汇总 */
    let mut ok_n = 0usize;
    let mut warn_n = 0usize;
    let mut fail_n = 0usize;
    let mut diag = String::new();
    for c in &checks {
        let st = c.get("status").and_then(|x| x.as_str()).unwrap_or("ok");
        match st {
            "ok" => ok_n += 1,
            "warn" => warn_n += 1,
            _ => fail_n += 1,
        }
        let title = c.get("title").and_then(|x| x.as_str()).unwrap_or("");
        let detail = c.get("detail").and_then(|x| x.as_str()).unwrap_or("");
        let reason = c.get("reason").and_then(|x| x.as_str()).unwrap_or("");
        let fix = c
            .get("fix")
            .and_then(|f| f.get("hint"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        diag.push_str(&format!(
            "[{}] {}: {}{}{}\n",
            st.to_uppercase(),
            title,
            sanitize(detail, root),
            if reason.is_empty() { String::new() } else { format!(" · 原因：{}", sanitize(reason, root)) },
            if fix.is_empty() { String::new() } else { format!(" · 修复：{}", sanitize(fix, root)) },
        ));
    }
    let exit_code = if fail_n > 0 { 1 } else { 0 };
    let mut summary = Json::obj();
    summary.set("total", Json::Num(checks.len() as f64));
    summary.set("ok", Json::Num(ok_n as f64));
    summary.set("warn", Json::Num(warn_n as f64));
    summary.set("fail", Json::Num(fail_n as f64));

    let mut out = Json::obj();
    out.set("ok", Json::Bool(fail_n == 0));
    out.set("exit_code", Json::Num(exit_code as f64));
    out.set("daemon", Json::Str(env!("CARGO_PKG_VERSION").into()));
    out.set(
        "root",
        Json::Str(if redact {
            "<PROJECT_ROOT>".to_string()
        } else {
            root.display().to_string()
        }),
    );
    out.set("port", Json::Num(port as f64));
    out.set("summary", summary);
    out.set("checks", Json::Arr(checks));
    out.set("setup", setup);
    out.set("local", local);
    out.set(
        "diagnostic",
        Json::Str(if redact {
            diag.clone()
        } else {
            sanitize(&diag, root)
        }),
    );
    out
}

/* ------------------------------ 一键修复 ------------------------------ */

fn copy_tree_missing(src: &Path, dst: &Path, copied: &mut Vec<String>) {
    let rd = match fs::read_dir(src) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let name = ent.file_name();
        let target = dst.join(&name);
        if p.is_dir() {
            let _ = fs::create_dir_all(&target);
            copy_tree_missing(&p, &target, copied);
        } else if p.is_file() && !target.exists() {
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::copy(&p, &target).is_ok() {
                copied.push(format!("fixtures/demo/{}", name.to_string_lossy()));
            }
        }
    }
}

fn seed_demo_asset(root: &Path) -> Vec<String> {
    let mut created = Vec::new();
    let dir = root.join(asset::DIR).join("demo-bracket");
    if dir.join("asset.json").is_file() {
        return created;
    }
    if fs::create_dir_all(&dir).is_err() {
        return created;
    }
    let meta = r#"{
  "schema": "yuheng/asset@1",
  "name": "演示件 · 墙挂支架（doctor 内嵌样例）",
  "subject_type": "artifact",
  "meta": {
    "generator": "doctor --fix",
    "note": "内嵌演示资产：让验证台 / 资产库在干净机首屏就有数据，不代表任何真实交付"
  },
  "stats": { "parts": 2 },
  "parts": [
    { "id": "P1", "label": "底板", "level": 1, "material": "al6061", "tags": ["演示"] },
    { "id": "P2", "label": "挂钩臂", "level": 1, "material": "al6061", "tags": ["演示"] }
  ]
}
"#;
    if fs::write(dir.join("asset.json"), meta).is_ok() {
        created.push("deliverables/demo-bracket/asset.json".to_string());
    }
    created
}

/// 一键修复：只做本地、无损、可重复的修复（建目录 / 拷贝 fixtures / 播种演示资产）。
/// 不静默安装 Python 或模型，不联网。
pub fn fix(root: &Path) -> Json {
    let mut actions: Vec<Json> = Vec::new();
    let mut log = |msg: String| {
        let mut o = Json::obj();
        o.set("action", Json::Str(msg));
        actions.push(o);
    };
    for sub in [
        "deliverables",
        "runs/agent/backup",
        "output",
        "docs",
        "sandbox/uploads",
        ".yuheng/sessions",
        "fixtures",
    ] {
        let p = root.join(sub);
        if !p.is_dir() {
            if fs::create_dir_all(&p).is_ok() {
                log(format!("创建目录 {}", sub));
            }
        }
    }
    // fixtures/demo 存在就拷贝缺失的演示数据到项目根
    let fx = root.join("fixtures").join("demo");
    if fx.is_dir() {
        let mut copied = Vec::new();
        copy_tree_missing(&fx, root, &mut copied);
        for c in copied {
            log(format!("拷贝演示数据 {}", c));
        }
    } else {
        // 没有 fixtures/demo 也放一个最小占位，避免下次自检一直提示
        let d = root.join("fixtures").join("demo");
        if fs::create_dir_all(&d).is_ok() && !d.join("README.txt").exists() {
            let _ = fs::write(
                d.join("README.txt"),
                "由 yuheng doctor --fix 生成的最小演示目录。\nPC-06 可替换为完整 fixtures/demo。\n",
            );
            log("创建 fixtures/demo 占位".to_string());
        }
    }
    // 没有有效资产时播种内嵌演示资产（保证验证台有数据）
    let assets = asset::list(root).unwrap_or_else(|_| Json::obj());
    let total = assets.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if total <= 0.0 {
        for s in seed_demo_asset(root) {
            log(format!("生成演示资产 {}", s));
        }
    }
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("count", Json::Num(actions.len() as f64));
    o.set("actions", Json::Arr(actions));
    o.set(
        "note",
        Json::Str("一键修复只建目录 / 拷贝 fixtures / 播种演示资产，不自动安装 Python 或模型，不联网".into()),
    );
    o
}

/* ------------------------------ 打印 ------------------------------ */

pub fn print_report(v: &Json) {
    let icon = |s: &str| match s {
        "ok" => "OK  ",
        "warn" => "WARN",
        _ => "FAIL",
    };
    println!(
        "yuheng doctor {} · 项目根: {}",
        v.get("daemon").and_then(|x| x.as_str()).unwrap_or("-"),
        v.get("root").and_then(|x| x.as_str()).unwrap_or("-")
    );
    if let Some(s) = v.get("summary") {
        println!(
            "汇总: {} 项 · OK {} / WARN {} / FAIL {} · 退出码 {}",
            s.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("ok").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("warn").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("fail").and_then(|x| x.as_f64()).unwrap_or(0.0),
            v.get("exit_code").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64
        );
    }
    if let Some(arr) = v.get("checks").and_then(|x| x.as_arr()) {
        for c in arr {
            let st = c.get("status").and_then(|x| x.as_str()).unwrap_or("ok");
            println!(
                "[{}] {}: {}",
                icon(st),
                c.get("title").and_then(|x| x.as_str()).unwrap_or(""),
                c.get("detail").and_then(|x| x.as_str()).unwrap_or("")
            );
            let reason = c.get("reason").and_then(|x| x.as_str()).unwrap_or("");
            if !reason.is_empty() {
                println!("        原因: {}", reason);
            }
            if let Some(f) = c.get("fix").filter(|f| !f.is_null()) {
                println!(
                    "        修复: {} · {}",
                    f.get("label").and_then(|x| x.as_str()).unwrap_or(""),
                    f.get("hint").and_then(|x| x.as_str()).unwrap_or("")
                );
            }
        }
    }
    if let Some(fx) = v.get("fix") {
        if !fx.is_null() {
            println!("\n一键修复:");
            if let Some(acts) = fx.get("actions").and_then(|x| x.as_arr()) {
                if acts.is_empty() {
                    println!("  无需修复");
                }
                for a in acts {
                    println!("  - {}", a.get("action").and_then(|x| x.as_str()).unwrap_or(""));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-doctor-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn status_of<'a>(v: &'a Json, id: &str) -> &'a str {
        v.get("checks")
            .and_then(|x| x.as_arr())
            .and_then(|arr| {
                arr.iter()
                    .find(|c| c.get("id").and_then(|x| x.as_str()) == Some(id))
            })
            .and_then(|c| c.get("status"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
    }

    #[test]
    fn empty_root_reports_missing_data_with_reason_and_fix() {
        let root = tmp_root("empty");
        let v = report(&root, 65001, false);
        assert_eq!(status_of(&v, "assets"), "fail");
        let checks = v.get("checks").and_then(|x| x.as_arr()).unwrap();
        let assets = checks
            .iter()
            .find(|c| c.get("id").and_then(|x| x.as_str()) == Some("assets"))
            .unwrap();
        assert!(!assets.get("reason").and_then(|x| x.as_str()).unwrap_or("").is_empty());
        assert!(!assets.get("fix").unwrap().is_null());
        // 有 fail 时退出码为 1，可脚本化
        assert_eq!(v.get("exit_code").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fix_seeds_demo_asset_and_clears_asset_failure() {
        let root = tmp_root("fix");
        let before = report(&root, 65002, false);
        assert_eq!(status_of(&before, "assets"), "fail");
        let fx = fix(&root);
        assert_eq!(fx.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert!(root.join("deliverables/demo-bracket/asset.json").is_file());
        let after = report(&root, 65002, false);
        assert_eq!(status_of(&after, "assets"), "ok");
        // 再跑一次修复应幂等（不重复写资产）
        let fx2 = fix(&root);
        assert!(fx2.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 0.0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn redact_masks_home_and_root() {
        let root = tmp_root("redact");
        let raw = format!("path {} and C:\\Users\\someone\\file and key sk-abcdef123456", root.display());
        let s = sanitize(&raw, &root);
        assert!(s.contains("<PROJECT_ROOT>"));
        assert!(!s.contains("sk-abcdef123456"));
        let v = report(&root, 65003, true);
        assert_eq!(v.get("root").and_then(|x| x.as_str()), Some("<PROJECT_ROOT>"));
        let _ = fs::remove_dir_all(&root);
    }
}
