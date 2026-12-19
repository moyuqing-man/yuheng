//! 结构化测试执行（零第三方依赖）：`test.run`。
//!
//! 设计取舍：
//! 1. 不猜单测框架：按工程标记（Cargo.toml / go.mod / pytest 配置 / unittest 文件 / node 测试文件）识别，
//!    也允许显式传 framework= 覆盖；
//! 2. 输出统一统计（passed/failed/skipped/failed_tests/summary），其余细节放 output_tail；
//! 3. 执行类工具：走审批链；超时由 run_capture 杀进程树，避免测试子进程残留。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use yuheng_daemon::fsutil::safe_path;
use yuheng_daemon::json::Json;

use crate::lsp::run_capture;
use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn rel_display(root: &Path, p: &Path) -> String {
    let rc = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let pc = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    match pc.strip_prefix(&rc) {
        Ok(x) if x.as_os_str().is_empty() => ".".to_string(),
        Ok(x) => x.to_string_lossy().replace('\\', "/"),
        Err(_) => p.to_string_lossy().to_string(),
    }
}

/* ------------------------------ 框架探测 ------------------------------ */

fn find_up(base: &Path, root: &Path, marker: &str) -> Option<PathBuf> {
    let rc = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut cur: Option<PathBuf> = Some(base.to_path_buf());
    while let Some(d) = cur {
        if d.join(marker).exists() {
            return Some(d);
        }
        let dc = d.canonicalize().unwrap_or_else(|_| d.clone());
        if dc == rc {
            break;
        }
        cur = d.parent().map(|x| x.to_path_buf());
    }
    None
}

fn scan_test_ext(dir: &Path, exts: &[&str], pred: &dyn Fn(&str) -> bool) -> bool {
    fn walk(dir: &Path, depth: usize, exts: &[&str], pred: &dyn Fn(&str) -> bool) -> bool {
        if depth > 3 {
            return false;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return false;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if matches!(
                    name.as_str(),
                    "node_modules" | "target" | ".git" | ".venv" | "venv" | "__pycache__" | ".yuheng" | "dist" | "build"
                ) {
                    continue;
                }
                if walk(&p, depth + 1, exts, pred) {
                    return true;
                }
            } else if ft.is_file() {
                let ext = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if exts.contains(&ext.as_str()) && pred(&name) {
                    return true;
                }
            }
        }
        false
    }
    walk(dir, 0, exts, pred)
}

fn python_evidence(base: &Path) -> bool {
    if base.join("pytest.ini").is_file() || base.join("conftest.py").is_file() {
        return true;
    }
    if let Ok(t) = fs::read_to_string(base.join("pyproject.toml")) {
        if t.contains("pytest") {
            return true;
        }
    }
    if let Ok(t) = fs::read_to_string(base.join("setup.cfg")) {
        if t.contains("[tool:pytest]") {
            return true;
        }
    }
    scan_test_ext(base, &["py"], &|n| {
        n.starts_with("test_") || n.ends_with("_test.py")
    })
}

fn node_evidence(base: &Path) -> bool {
    scan_test_ext(base, &["js", "mjs", "cjs", "ts", "tsx"], &|n| {
        let l = n.to_ascii_lowercase();
        l.contains(".test.") || l.contains("_test.") || l.starts_with("test-") || l.starts_with("test.")
    })
}

fn pick_python(root: &Path) -> &'static str {
    let mut cmd = crate::envsetup::command(root, "python");
    cmd.args(["-m", "pytest", "--version"]);
    match run_capture(&mut cmd, Duration::from_millis(8000)) {
        Ok((code, _, _, timed)) if code == 0 && !timed => "pytest",
        _ => "unittest",
    }
}

fn normalize_framework(s: &str, root: &Path) -> Result<&'static str, ToolError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "cargo" | "rust" => Ok("cargo"),
        "pytest" => Ok("pytest"),
        "unittest" => Ok("unittest"),
        "python" | "py" => Ok(pick_python(root)),
        "node" | "node:test" | "node-test" => Ok("node"),
        "go" | "golang" => Ok("go"),
        other => Err(terr(
            "bad_args",
            format!(
                "未知 framework：{}（可选 auto / cargo / pytest / unittest / node / go）",
                other
            ),
        )),
    }
}

/// 自动识别测试框架与工作目录；没把握时返回 None，由上层提示显式指定 framework。
fn detect_framework(
    root: &Path,
    base: &Path,
    target_file: Option<&Path>,
) -> Option<(&'static str, PathBuf)> {
    if let Some(f) = target_file {
        let ext = f
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "py" => return Some((pick_python(root), base.to_path_buf())),
            "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" => {
                let wd = find_up(base, root, "package.json").unwrap_or_else(|| base.to_path_buf());
                return Some(("node", wd));
            }
            "rs" => {
                let wd = find_up(base, root, "Cargo.toml").unwrap_or_else(|| base.to_path_buf());
                return Some(("cargo", wd));
            }
            "go" => {
                let wd = find_up(base, root, "go.mod").unwrap_or_else(|| base.to_path_buf());
                return Some(("go", wd));
            }
            _ => {}
        }
    }
    // 1) 当前目录直接标记
    if base.join("Cargo.toml").is_file() {
        return Some(("cargo", base.to_path_buf()));
    }
    if base.join("go.mod").is_file() {
        return Some(("go", base.to_path_buf()));
    }
    if python_evidence(base) {
        return Some((pick_python(root), base.to_path_buf()));
    }
    if node_evidence(base) {
        return Some(("node", base.to_path_buf()));
    }
    // 2) 往上找工程根（子目录里跑测试）
    if let Some(md) = find_up(base, root, "Cargo.toml") {
        return Some(("cargo", md));
    }
    if let Some(md) = find_up(base, root, "go.mod") {
        return Some(("go", md));
    }
    if let Some(pd) = find_up(base, root, "package.json") {
        if node_evidence(&pd) {
            return Some(("node", pd));
        }
    }
    None
}

/* ------------------------------ 输出解析 ------------------------------ */

#[derive(Debug, Default, Clone)]
struct TestStats {
    parsed: bool,
    passed: usize,
    failed: usize,
    skipped: usize,
    failed_tests: Vec<String>,
}

fn push_unique(v: &mut Vec<String>, name: &str) {
    let n = name.trim();
    if !n.is_empty() && !n.ends_with(':') && !v.iter().any(|x| x == n) {
        v.push(n.to_string());
    }
}

fn parse_cargo(out: &str) -> TestStats {
    let mut st = TestStats::default();
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test result:") {
            st.parsed = true;
            for part in rest.split(';') {
                let toks: Vec<&str> = part.split_whitespace().collect();
                for i in 0..toks.len().saturating_sub(1) {
                    if let Ok(n) = toks[i].replace(',', "").parse::<usize>() {
                        match toks[i + 1] {
                            "passed" => st.passed += n,
                            "failed" => st.failed += n,
                            "ignored" => st.skipped += n,
                            _ => {}
                        }
                    }
                }
            }
        } else if t.starts_with("test ") && t.ends_with(" ... FAILED") {
            // 详细输出：test tests::broken ... FAILED
            let name = t
                .trim_start_matches("test ")
                .trim_end_matches(" ... FAILED");
            push_unique(&mut st.failed_tests, name);
        } else if let Some(name) = t.strip_suffix(" --- FAILED") {
            // --quiet 紧凑输出：tests::broken --- FAILED
            push_unique(&mut st.failed_tests, name);
        }
    }
    if st.failed == 0 && !st.failed_tests.is_empty() {
        st.failed = st.failed_tests.len();
    }
    st
}

fn parse_pytest(out: &str) -> TestStats {
    let mut st = TestStats::default();
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("FAILED ") {
            let name = rest.split(" - ").next().unwrap_or(rest).trim();
            push_unique(&mut st.failed_tests, name);
            continue;
        }
        if let Some(rest) = t.strip_prefix("ERROR ") {
            let name = rest.split(" - ").next().unwrap_or(rest).trim();
            push_unique(&mut st.failed_tests, name);
            continue;
        }
        // 汇总行：=== 1 failed, 2 passed in 0.05s === / === no tests ran in 0.01s ===
        if t.contains(" in ")
            && (t.contains(" passed")
                || t.contains(" failed")
                || t.contains(" error")
                || t.contains("no tests ran"))
        {
            let core = t.trim_matches('=').trim();
            let mut any = false;
            for part in core.split(',') {
                let toks: Vec<&str> = part.split_whitespace().collect();
                if toks.len() >= 2 {
                    if let Ok(n) = toks[0].parse::<usize>() {
                        match toks[1] {
                            "passed" => {
                                st.passed += n;
                                any = true;
                            }
                            "failed" => {
                                st.failed += n;
                                any = true;
                            }
                            "error" | "errors" => {
                                st.failed += n;
                                any = true;
                            }
                            "skipped" | "xfailed" => {
                                st.skipped += n;
                                any = true;
                            }
                            "xpassed" => {
                                st.passed += n;
                                any = true;
                            }
                            _ => {}
                        }
                    } else if toks[0] == "no" && toks[1] == "tests" {
                        any = true;
                    }
                }
            }
            if any {
                st.parsed = true;
            }
        }
    }
    if st.failed == 0 && !st.failed_tests.is_empty() {
        st.failed = st.failed_tests.len();
    }
    st
}

fn parse_node(out: &str) -> TestStats {
    let mut st = TestStats::default();
    let mut saw_summary = false;
    for raw in out.lines() {
        let line = raw.trim();
        // spec 报告：ℹ pass 11；TAP 报告：# pass 11
        let normalized = line
            .strip_prefix('ℹ')
            .or_else(|| line.strip_prefix('#'))
            .map(|s| s.trim());
        if let Some(rest) = normalized {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            if toks.len() >= 2 {
                if let Ok(n) = toks[1].parse::<usize>() {
                    match toks[0] {
                        "tests" => {
                            st.parsed = true;
                            saw_summary = true;
                        }
                        "pass" => {
                            st.passed = n;
                            st.parsed = true;
                            saw_summary = true;
                        }
                        "fail" => {
                            st.failed = n;
                            st.parsed = true;
                            saw_summary = true;
                        }
                        "skipped" | "cancelled" | "todo" => st.skipped += n,
                        _ => {}
                    }
                }
            }
            continue;
        }
        if line.starts_with('✖') {
            let mut name = line.trim_start_matches('✖').trim();
            if let Some(i) = name.rfind(" (") {
                name = name[..i].trim();
            }
            push_unique(&mut st.failed_tests, name);
        } else if let Some(rest) = line.strip_prefix("not ok ") {
            let name = if let Some(i) = rest.find(" - ") {
                rest[i + 3..].trim()
            } else {
                rest.trim()
            };
            push_unique(&mut st.failed_tests, name);
        }
    }
    if !saw_summary && !st.failed_tests.is_empty() {
        st.failed = st.failed_tests.len();
        st.parsed = true;
    }
    if st.failed == 0 && !st.failed_tests.is_empty() {
        st.failed = st.failed_tests.len();
    }
    st
}

fn parse_unittest(out: &str) -> TestStats {
    let mut st = TestStats::default();
    let mut ran: Option<usize> = None;
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Ran ") {
            if let Ok(n) = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .parse::<usize>()
            {
                ran = Some(n);
            }
            continue;
        }
        if t == "OK" || t.starts_with("OK (") {
            st.parsed = true;
            let inner = t.trim_start_matches("OK").trim().trim_matches('(').trim_matches(')');
            for part in inner.split(',') {
                let part = part.trim();
                if let Some(v) = part
                    .strip_prefix("skipped=")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    st.skipped = v;
                }
            }
            st.passed = ran.unwrap_or(0).saturating_sub(st.skipped);
            continue;
        }
        if t == "FAILED" || t.starts_with("FAILED (") {
            st.parsed = true;
            let inner = t.trim_start_matches("FAILED").trim().trim_matches('(').trim_matches(')');
            let (mut failures, mut errors, mut skipped) = (0usize, 0usize, 0usize);
            for part in inner.split(',') {
                let part = part.trim();
                if let Some(v) = part
                    .strip_prefix("failures=")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    failures = v;
                }
                if let Some(v) = part
                    .strip_prefix("errors=")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    errors = v;
                }
                if let Some(v) = part
                    .strip_prefix("skipped=")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    skipped = v;
                }
            }
            st.failed = failures + errors;
            st.skipped = skipped;
            st.passed = ran.unwrap_or(0).saturating_sub(st.failed + st.skipped);
            continue;
        }
        if t.starts_with("FAIL: ") || t.starts_with("ERROR: ") {
            let rest = t.split_once(':').map(|x| x.1).unwrap_or("").trim();
            let name = rest.split_whitespace().next().unwrap_or(rest);
            push_unique(&mut st.failed_tests, name);
        }
    }
    st
}

fn parse_go(out: &str) -> TestStats {
    let mut st = TestStats::default();
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("--- FAIL: ") {
            let name = rest.split_whitespace().next().unwrap_or("");
            push_unique(&mut st.failed_tests, name);
            st.failed += 1;
            st.parsed = true;
        } else if t.starts_with("--- PASS: ") {
            st.passed += 1;
            st.parsed = true;
        } else if t.starts_with("ok ") || t == "PASS" || t.starts_with("FAIL") || t.starts_with("FAIL\t") {
            st.parsed = true;
        }
    }
    st
}

fn parse_output(framework: &str, out: &str) -> TestStats {
    match framework {
        "cargo" => parse_cargo(out),
        "pytest" => parse_pytest(out),
        "node" => parse_node(out),
        "unittest" => parse_unittest(out),
        "go" => parse_go(out),
        _ => TestStats::default(),
    }
}

/* ------------------------------ 命令组装 ------------------------------ */

struct CmdSpec {
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    display: String,
}

fn build_command(framework: &str, work_dir: &Path, file_arg: Option<&str>, filter: &str) -> CmdSpec {
    let (program, args): (&str, Vec<String>) = match framework {
        "cargo" => {
            let mut a: Vec<String> = vec!["test".into(), "--quiet".into()];
            if !filter.is_empty() {
                a.push(filter.to_string());
            }
            ("cargo", a)
        }
        "pytest" => {
            let mut a: Vec<String> = vec!["-m".into(), "pytest".into(), "-q".into(), "-rf".into()];
            if !filter.is_empty() {
                a.push("-k".into());
                a.push(filter.to_string());
            }
            if let Some(f) = file_arg {
                a.push(f.to_string());
            }
            ("python", a)
        }
        "unittest" => {
            if !filter.is_empty() {
                ("python", vec!["-m".into(), "unittest".into(), "-v".into(), filter.to_string()])
            } else {
                let mut a: Vec<String> = vec!["-m".into(), "unittest".into(), "discover".into(), "-v".into()];
                if let Some(f) = file_arg {
                    let p = Path::new(f);
                    let start = p
                        .parent()
                        .filter(|x| !x.as_os_str().is_empty())
                        .map(|x| x.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|| ".".to_string());
                    a.push("-s".into());
                    a.push(start);
                    if let Some(name) = p.file_name().and_then(|x| x.to_str()) {
                        a.push("-p".into());
                        a.push(name.to_string());
                    }
                }
                ("python", a)
            }
        }
        "node" => {
            let mut a: Vec<String> = vec!["--test".into()];
            if !filter.is_empty() {
                a.push(format!("--test-name-pattern={}", filter));
            }
            if let Some(f) = file_arg {
                a.push(f.to_string());
            }
            ("node", a)
        }
        "go" => {
            let mut a: Vec<String> = vec!["test".into()];
            if !filter.is_empty() {
                a.push("-run".into());
                a.push(filter.to_string());
            }
            a.push("./...".into());
            ("go", a)
        }
        _ => ("", Vec::new()),
    };
    let display = std::iter::once(program.to_string())
        .chain(args.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ");
    CmdSpec {
        program: program.to_string(),
        args,
        cwd: work_dir.to_path_buf(),
        display,
    }
}

fn tail_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[chars.len() - n..].iter().collect()
}

/* ------------------------------ 工具入口 ------------------------------ */

/// `test.run`：跑工程测试并解析通过/失败统计（执行类，会弹审批）。
pub fn test_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let started = Instant::now();
    let rel = arg(args, "path").unwrap_or(".");
    let p = safe_path(root, rel)?;
    let timeout = Duration::from_millis(
        args.get("timeout_ms")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(180_000)
            .clamp(3_000, 600_000),
    );
    let filter = arg(args, "filter").map(|s| s.trim().to_string()).unwrap_or_default();
    let (base_dir, target_file) = if p.is_file() {
        (
            p.parent().map(|x| x.to_path_buf()).unwrap_or_else(|| root.to_path_buf()),
            Some(p.clone()),
        )
    } else {
        (p.clone(), None)
    };
    let fw_arg = arg(args, "framework").unwrap_or("auto").to_ascii_lowercase();
    let (framework, work_dir) = if fw_arg.is_empty() || fw_arg == "auto" {
        match detect_framework(root, &base_dir, target_file.as_deref()) {
            Some(x) => x,
            None => {
                return Err(terr(
                    "bad_args",
                    format!(
                        "没能自动判断 {} 的测试框架（没找到 Cargo.toml / go.mod / pytest 配置 / unittest 文件 / node 测试文件）；请用 framework= cargo|pytest|unittest|node|go 指定",
                        rel
                    ),
                ))
            }
        }
    } else {
        let fw = normalize_framework(&fw_arg, root)?;
        let wd = match fw {
            "cargo" => find_up(&base_dir, root, "Cargo.toml").unwrap_or_else(|| base_dir.clone()),
            "go" => find_up(&base_dir, root, "go.mod").unwrap_or_else(|| base_dir.clone()),
            "node" => find_up(&base_dir, root, "package.json").unwrap_or_else(|| base_dir.clone()),
            _ => base_dir.clone(),
        };
        (fw, wd)
    };

    let file_arg: Option<String> = target_file.as_ref().and_then(|f| {
        let wc = work_dir.canonicalize().unwrap_or_else(|_| work_dir.clone());
        let fc = f.canonicalize().unwrap_or_else(|_| f.clone());
        fc.strip_prefix(&wc)
            .ok()
            .map(|x| x.to_string_lossy().replace('\\', "/"))
    });

    let spec = build_command(framework, &work_dir, file_arg.as_deref(), &filter);
    let mut cmd = crate::envsetup::command(root, &spec.program);
    cmd.args(&spec.args);
    cmd.current_dir(&spec.cwd);
    let (code, out, err, timed_out) = run_capture(&mut cmd, timeout).map_err(|e| {
        terr(
            "env_missing",
            format!(
                "无法启动测试命令 `{}`：{}（检查 {} 是否在 PATH，或运行 env.setup 自动配置）",
                spec.display, e, spec.program
            ),
        )
    })?;
    let mut combined = out.trim_end().to_string();
    if !err.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(err.trim_end());
    }
    let stats = parse_output(framework, &combined);
    let total = stats.passed + stats.failed + stats.skipped;
    let ok = !timed_out && code == 0 && stats.failed == 0;
    let summary = if timed_out {
        format!(
            "{} 超时（>{}ms）已被终止；可调大 timeout_ms 或给 filter 缩小范围",
            framework,
            timeout.as_millis()
        )
    } else if stats.parsed {
        format!(
            "{}：{} 通过，{} 失败，{} 跳过（exit={}）",
            framework, stats.passed, stats.failed, stats.skipped, code
        )
    } else {
        format!(
            "{}：命令退出码 {}，未解析到测试统计（可能编译失败或测试收集出错，看 output_tail）",
            framework, code
        )
    };

    let mut outj = Json::obj();
    outj.set("ok", Json::Bool(ok));
    outj.set("framework", Json::Str(framework.into()));
    outj.set("cmd", Json::Str(spec.display));
    outj.set("resolved", Json::Str(crate::envsetup::display_path(root, &spec.program)));
    outj.set("cwd", Json::Str(rel_display(root, &spec.cwd)));
    outj.set("path", Json::Str(rel.replace('\\', "/")));
    outj.set("exit_code", Json::Num(code as f64));
    outj.set("timed_out", Json::Bool(timed_out));
    outj.set("parsed", Json::Bool(stats.parsed));
    outj.set("passed", Json::Num(stats.passed as f64));
    outj.set("failed", Json::Num(stats.failed as f64));
    outj.set("skipped", Json::Num(stats.skipped as f64));
    outj.set("total", Json::Num(total as f64));
    outj.set(
        "failed_tests",
        Json::Arr(stats.failed_tests.iter().map(|s| Json::Str(s.clone())).collect()),
    );
    outj.set("summary", Json::Str(summary));
    outj.set("duration_ms", Json::Num(started.elapsed().as_millis() as f64));
    outj.set("output_tail", Json::Str(tail_chars(&combined, 4000)));
    outj.set(
        "hint",
        Json::Str("失败时先看 failed_tests / output_tail，用 fs.read 精读、fs.edit 修复后重跑 test.run。".into()),
    );
    Ok(outj)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-testrun-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn parsers_handle_cargo_pytest_node_unittest() {
        let cargo_out = "running 3 tests\ntest a ... ok\ntest b ... FAILED\ntest c ... ignored\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; finished in 0.00s\n";
        let c = parse_cargo(cargo_out);
        assert!(c.parsed);
        assert_eq!((c.passed, c.failed, c.skipped), (3, 1, 1));
        assert_eq!(c.failed_tests, vec!["b".to_string()]);

        // cargo test --quiet 的紧凑失败行：<name> --- FAILED
        let cargo_quiet = "\nrunning 2 tests\ntests::ok --- ok\ntests::broken --- FAILED\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored; finished in 0.01s\n";
        let cq = parse_cargo(cargo_quiet);
        assert!(cq.parsed);
        assert_eq!((cq.passed, cq.failed), (1, 1));
        assert_eq!(cq.failed_tests, vec!["tests::broken".to_string()]);

        let pytest_out = "..F\n=================================== FAILURES ===================================\nFAILED tests/test_calc.py::test_div - ZeroDivisionError\n=========================== 1 failed, 2 passed in 0.03s ===========================\n";
        let p = parse_pytest(pytest_out);
        assert!(p.parsed);
        assert_eq!((p.passed, p.failed), (2, 1));
        assert_eq!(p.failed_tests, vec!["tests/test_calc.py::test_div".to_string()]);

        let node_spec = "✔ adds (1.2ms)\n✖ fails (0.5ms)\nℹ tests 2\nℹ suites 0\nℹ pass 1\nℹ fail 1\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\n";
        let n = parse_node(node_spec);
        assert!(n.parsed);
        assert_eq!((n.passed, n.failed), (1, 1));
        assert!(n.failed_tests.contains(&"fails".to_string()));

        let node_tap = "TAP version 13\nok 1 - adds\nnot ok 2 - fails\n1..2\n# tests 2\n# pass 1\n# fail 1\n";
        let nt = parse_node(node_tap);
        assert!(nt.parsed);
        assert_eq!((nt.passed, nt.failed), (1, 1));
        assert_eq!(nt.failed_tests, vec!["fails".to_string()]);

        let ut = "test_a (t.TestA) ... ok\ntest_b (t.TestA) ... FAIL\n\n======================================================================\nFAIL: test_b (t.TestA)\n----------------------------------------------------------------------\nRan 2 tests in 0.001s\n\nFAILED (failures=1)\n";
        let u = parse_unittest(ut);
        assert!(u.parsed);
        assert_eq!((u.passed, u.failed), (1, 1));
        assert!(u.failed_tests.contains(&"test_b".to_string()));

        let ok_ut = "test_a (t.TestA) ... ok\n\n----------------------------------------------------------------------\nRan 1 test in 0.001s\n\nOK (skipped=0)\n";
        let ok_u = parse_unittest(ok_ut);
        assert!(ok_u.parsed);
        assert_eq!((ok_u.passed, ok_u.failed), (1, 0));
    }

    #[test]
    fn detect_framework_prefers_project_markers() {
        let root = tmp("detect");
        fs::write(root.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        assert_eq!(
            detect_framework(&root, &root.join("src"), None).map(|x| x.0),
            Some("cargo")
        );
        let root2 = tmp("detect2");
        fs::create_dir_all(root2.join("tests")).unwrap();
        fs::write(root2.join("tests/test_a.py"), "def test_a():\n    assert True\n").unwrap();
        assert!(matches!(
            detect_framework(&root2, &root2, None).map(|x| x.0),
            Some("pytest") | Some("unittest")
        ));
        let root3 = tmp("detect3");
        fs::write(root3.join("a.test.mjs"), "// test\n").unwrap();
        assert_eq!(detect_framework(&root3, &root3, None).map(|x| x.0), Some("node"));
        let root4 = tmp("detect4");
        assert!(detect_framework(&root4, &root4, None).is_none());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
        let _ = fs::remove_dir_all(&root3);
        let _ = fs::remove_dir_all(&root4);
    }

    #[test]
    fn test_run_executes_python_and_reports_failures() {
        if Command::new("python").arg("--version").output().is_err() {
            return;
        }
        let root = tmp("py");
        fs::write(
            root.join("test_calc.py"),
            "import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(1 + 1, 2)\n    def test_bad(self):\n        self.assertEqual(1, 2)\n",
        )
        .unwrap();
        let r = test_run(&root, &amap(&[("path", ".")])).unwrap();
        let fw = r.get("framework").and_then(|x| x.as_str()).unwrap_or("").to_string();
        assert_eq!(r.get("ok").and_then(|x| x.as_bool()), Some(false), "{}", r.to_compact());
        assert_eq!(r.get("parsed").and_then(|x| x.as_bool()), Some(true), "{}", r.to_compact());
        assert_eq!(r.get("passed").and_then(|x| x.as_f64()), Some(1.0), "{}", r.to_compact());
        assert_eq!(r.get("failed").and_then(|x| x.as_f64()), Some(1.0), "{}", r.to_compact());
        let names = r.get("failed_tests").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        assert!(
            names.iter().any(|x| x.as_str().unwrap_or("").contains("test_bad")),
            "failed_tests={:?} fw={} out={}",
            names,
            fw,
            r.to_compact()
        );
        // 只跑通过的用例（filter）：pytest 用 -k 方法名；unittest 用点分路径
        let pick = if fw == "pytest" { "test_ok" } else { "test_calc.T.test_ok" };
        let okr = test_run(&root, &amap(&[("path", "."), ("filter", pick)])).unwrap();
        assert_eq!(okr.get("ok").and_then(|x| x.as_bool()), Some(true), "{}", okr.to_compact());
        assert_eq!(okr.get("passed").and_then(|x| x.as_f64()), Some(1.0), "{}", okr.to_compact());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_run_executes_node_tests() {
        if Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let root = tmp("node");
        fs::write(
            root.join("calc.test.mjs"),
            "import test from 'node:test';\nimport assert from 'node:assert/strict';\ntest('adds', () => { assert.equal(1 + 1, 2); });\ntest('broken', () => { assert.equal(1, 2); });\n",
        )
        .unwrap();
        let r = test_run(&root, &amap(&[])).unwrap();
        assert_eq!(r.get("framework").and_then(|x| x.as_str()), Some("node"), "{}", r.to_compact());
        assert_eq!(r.get("ok").and_then(|x| x.as_bool()), Some(false), "{}", r.to_compact());
        assert_eq!(r.get("parsed").and_then(|x| x.as_bool()), Some(true), "{}", r.to_compact());
        assert_eq!(r.get("passed").and_then(|x| x.as_f64()), Some(1.0), "{}", r.to_compact());
        assert_eq!(r.get("failed").and_then(|x| x.as_f64()), Some(1.0), "{}", r.to_compact());
        let _ = fs::remove_dir_all(&root);
    }
}
