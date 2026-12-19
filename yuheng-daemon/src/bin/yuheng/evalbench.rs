//! 本地评测 / 回放基准（`eval.run`）：确定性跑一组本机工具用例，不调用任何大模型。
//!
//! - 内置套件（`suite` 留空）：在隔离临时目录里逐案执行——image.info、doc.render(html)、
//!   doc.render(pdf)→doc.read 中文往返、code.outline / code.index、路径越界守卫、env.check 就绪度、
//!   可选 Python 语法诊断（没有 python 就标 skipped）；每个用例的临时目录用完即删。
//! - 自定义套件（`suite=<项目内 JSON 路径>`）：`[{id,title?,tool,args,expect}]` 或
//!   `{schema:"yuheng/eval-suite@1", cases:[...]}`；直接经 `tools::call` 在项目根执行（可作回归/回放）。
//! - `expect`：`ok`（默认 true）、`contains` / `not_contains`（在紧凑或格式化 JSON 里找子串）、
//!   `error_code`（ok=false 时校验错误码）、`keys`（返回对象必须有这些键）、`equals`（字段精确相等）。
//! - 报告写 `.yuheng/eval/last-report.json`（`report` 可改），读旧报告给出 `previous` 与 `delta_pass_rate`。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::{safe_new_path, safe_path};
use yuheng_daemon::json::{self, Json};

use crate::tools::ToolError;

const REPORT_DEFAULT: &str = ".yuheng/eval/last-report.json";
const REPORT_SCHEMA: &str = "yuheng/eval-report@1";
const SUITE_SCHEMA: &str = "yuheng/eval-suite@1";
const MAX_CASES: usize = 100;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn clip(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn hm(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn json_obj_to_args(v: &Json) -> HashMap<String, String> {
    let mut m: HashMap<String, String> = HashMap::new();
    if let Json::Obj(kv) = v {
        for (k, val) in kv {
            match val {
                Json::Str(s) => {
                    m.insert(k.clone(), s.clone());
                }
                Json::Null => {}
                other => {
                    m.insert(k.clone(), other.to_compact());
                }
            }
        }
    }
    m
}

/* ------------------------------ 单用例判定 ------------------------------ */

#[derive(Debug, Clone)]
struct CaseSpec {
    id: String,
    title: String,
    tool: String,
    args: Json,
    expect: Json,
}

#[derive(Debug, Clone)]
struct CaseResult {
    id: String,
    title: String,
    tool: String,
    /// "pass" | "fail" | "skip"
    status: &'static str,
    ms: f64,
    detail: String,
}

impl CaseResult {
    fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("id", Json::Str(self.id.clone()));
        o.set("title", Json::Str(self.title.clone()));
        o.set("tool", Json::Str(self.tool.clone()));
        o.set("ok", Json::Bool(self.status == "pass"));
        o.set("skipped", Json::Bool(self.status == "skip"));
        o.set("ms", Json::Num((self.ms * 10.0).round() / 10.0));
        o.set("detail", Json::Str(self.detail.clone()));
        o
    }
}

/// 按 expect 校验一次 `tools::call` 结果；返回 None 表示通过，Some(原因) 表示失败。
fn check_expect(res: &Result<Json, ToolError>, expect: &Json) -> Option<String> {
    let expect_ok = expect.get("ok").and_then(|x| x.as_bool()).unwrap_or(true);
    let mut problems: Vec<String> = Vec::new();
    match (res, expect_ok) {
        (Ok(v), true) => {
            if let Some(c) = expect.get("contains").and_then(|x| x.as_str()) {
                let compact = v.to_compact();
                let pretty = v.to_pretty();
                if !compact.contains(c) && !pretty.contains(c) {
                    problems.push(format!("输出里没找到 contains「{}」", c));
                }
            }
            if let Some(c) = expect.get("not_contains").and_then(|x| x.as_str()) {
                if v.to_compact().contains(c) || v.to_pretty().contains(c) {
                    problems.push(format!("输出里不该出现「{}」", c));
                }
            }
            if let Some(keys) = expect.get("keys").and_then(|x| x.as_arr()) {
                for k in keys {
                    if let Some(k) = k.as_str() {
                        if v.get(k).is_none() {
                            problems.push(format!("缺少返回字段 {}", k));
                        }
                    }
                }
            }
            if let Some(Json::Obj(kv)) = expect.get("equals") {
                for (k, want) in kv {
                    match v.get(k) {
                        Some(got) if got == want => {}
                        Some(got) => problems.push(format!(
                            "字段 {} 期望 {} 实际 {}",
                            k,
                            want.to_compact(),
                            got.to_compact()
                        )),
                        None => problems.push(format!("缺少返回字段 {}", k)),
                    }
                }
            }
        }
        (Err(e), true) => {
            problems.push(format!("期望成功，实际报错 [{}] {}", e.code, e.message));
        }
        (Ok(v), false) => {
            problems.push(format!(
                "期望失败，实际成功：{}",
                clip(&v.to_compact(), 160)
            ));
        }
        (Err(e), false) => {
            if let Some(code) = expect.get("error_code").and_then(|x| x.as_str()) {
                if e.code != code {
                    problems.push(format!("error_code 期望 {} 实际 {}", code, e.code));
                }
            }
            if let Some(c) = expect.get("contains").and_then(|x| x.as_str()) {
                if !e.message.contains(c) && !e.code.contains(c) {
                    problems.push(format!("错误信息里没找到「{}」", c));
                }
            }
        }
    }
    if problems.is_empty() {
        None
    } else {
        Some(problems.join("；"))
    }
}

fn finish(spec: &CaseSpec, started: Instant, problems: Option<String>) -> CaseResult {
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    match problems {
        None => CaseResult {
            id: spec.id.clone(),
            title: spec.title.clone(),
            tool: spec.tool.clone(),
            status: "pass",
            ms,
            detail: format!("ok（{:.0} ms）", ms),
        },
        Some(detail) => CaseResult {
            id: spec.id.clone(),
            title: spec.title.clone(),
            tool: spec.tool.clone(),
            status: "fail",
            ms,
            detail: clip(&detail, 400),
        },
    }
}

fn eval_case(root: &Path, spec: &CaseSpec) -> CaseResult {
    let started = Instant::now();
    let a = json_obj_to_args(&spec.args);
    let res = crate::tools::call(root, &spec.tool, &a);
    let problems = check_expect(&res, &spec.expect);
    finish(spec, started, problems)
}

/* ------------------------------ 内置套件 ------------------------------ */

enum Builtin {
    Single {
        spec: CaseSpec,
        prepare: Option<fn(&Path)>,
        verify: Option<fn(&Path) -> Result<(), String>>,
    },
    PdfRoundtrip,
    PyDiagnostics,
}

fn single_case(
    id: &str,
    title: &str,
    tool: &str,
    args: &[(&str, &str)],
    expect_json: &str,
) -> Builtin {
    let mut a = Json::obj();
    for (k, v) in args {
        a.set(k, Json::Str((*v).to_string()));
    }
    let expect = json::parse(expect_json).unwrap_or_else(|_| Json::obj());
    Builtin::Single {
        spec: CaseSpec {
            id: id.to_string(),
            title: title.to_string(),
            tool: tool.to_string(),
            args: a,
            expect,
        },
        prepare: None,
        verify: None,
    }
}

/// 最小 PNG 头（宽 2 高 3），供 image.info 用例使用。
fn tiny_png() -> Vec<u8> {
    let mut b = vec![137, 80, 78, 71, 13, 10, 26, 10];
    b.extend_from_slice(&[0, 0, 0, 13]);
    b.extend_from_slice(b"IHDR");
    b.extend_from_slice(&2u32.to_be_bytes());
    b.extend_from_slice(&3u32.to_be_bytes());
    b.extend_from_slice(&[8, 2, 0, 0, 0]);
    b.extend_from_slice(&[0, 0, 0, 0]);
    b
}

fn prep_png(root: &Path) {
    let dir = root.join("sandbox/uploads");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join("eval.png"), tiny_png());
}

fn prep_rust(root: &Path) {
    let dir = root.join("src");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(
        dir.join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub struct Metric {\n    pub name: String,\n}\n",
    );
}

fn verify_html(root: &Path) -> Result<(), String> {
    let html = fs::read_to_string(root.join("out/eval.html"))
        .map_err(|e| format!("没写出 out/eval.html：{}", e))?;
    if !html.contains("<h1") {
        return Err("HTML 里没有 <h1>（Markdown 标题未渲染）".into());
    }
    if !html.contains("<strong>加粗</strong>") {
        return Err("HTML 里没有 <strong>加粗</strong>（Markdown 加粗未渲染）".into());
    }
    Ok(())
}

fn builtin_cases() -> Vec<Builtin> {
    let mut cases: Vec<Builtin> = Vec::new();

    // 1) image.info
    let mut image_info = single_case(
        "image_info_png",
        "image.info 读 PNG 格式/尺寸/大小",
        "image.info",
        &[("path", "sandbox/uploads/eval.png")],
        r#"{"ok":true,"keys":["ok","format","mime","width","height","bytes"],"equals":{"format":"png","mime":"image/png","width":2,"height":3}}"#,
    );
    if let Builtin::Single { prepare, .. } = &mut image_info {
        *prepare = Some(prep_png);
    }
    cases.push(image_info);

    // 2) doc.render(html) + 产物校验
    let mut html = single_case(
        "doc_render_html",
        "doc.render 把 Markdown 渲染成 HTML",
        "doc.render",
        &[
            ("path", "out/eval.html"),
            (
                "content",
                "# 评测标题\n\n正文 **加粗** 与列表：\n\n- 项一\n- 项二\n",
            ),
        ],
        r#"{"ok":true,"keys":["ok","path","format","bytes","blocks"],"equals":{"ok":true,"format":"html"}}"#,
    );
    if let Builtin::Single { verify, .. } = &mut html {
        *verify = Some(verify_html);
    }
    cases.push(html);

    // 3) PDF 渲染 → doc.read 中文往返
    cases.push(Builtin::PdfRoundtrip);

    // 4) code.outline
    let mut outline = single_case(
        "code_outline_rs",
        "code.outline 看 Rust 文件符号大纲",
        "code.outline",
        &[("path", "src/lib.rs")],
        r#"{"ok":true,"keys":["path","lang","lines","count","symbols"],"contains":"add","equals":{"path":"src/lib.rs","lang":"rust"}}"#,
    );
    if let Builtin::Single { prepare, .. } = &mut outline {
        *prepare = Some(prep_rust);
    }
    cases.push(outline);

    // 5) code.index
    let mut index = single_case(
        "code_index_rs",
        "code.index 建代码索引",
        "code.index",
        &[("path", ".")],
        r#"{"ok":true,"keys":["ok","index","files","symbols","languages"],"equals":{"ok":true}}"#,
    );
    if let Builtin::Single { prepare, .. } = &mut index {
        *prepare = Some(prep_rust);
    }
    cases.push(index);

    // 6) 路径越界守卫
    cases.push(single_case(
        "path_guard_traversal",
        "路径越界守卫：fs.read 拒绝 ../",
        "fs.read",
        &[("path", "../outside.txt")],
        r#"{"ok":false,"error_code":"path"}"#,
    ));

    // 7) env.check 就绪度
    cases.push(single_case(
        "env_check_doc_render",
        "env.check 报告 doc_render 就绪",
        "env.check",
        &[],
        r#"{"ok":true,"keys":["ok","readiness","actions"],"contains":"doc_render","equals":{"ok":true}}"#,
    ));

    // 8) 可选：Python 语法诊断（没有 python 就 skipped）
    cases.push(Builtin::PyDiagnostics);

    cases
}

fn case_id(c: &Builtin) -> &str {
    match c {
        Builtin::Single { spec, .. } => &spec.id,
        Builtin::PdfRoundtrip => "doc_pdf_roundtrip",
        Builtin::PyDiagnostics => "python_diagnostics",
    }
}

fn case_title(c: &Builtin) -> &str {
    match c {
        Builtin::Single { spec, .. } => &spec.title,
        Builtin::PdfRoundtrip => "doc.render PDF → doc.read 中文往返",
        Builtin::PyDiagnostics => "Python 语法诊断（code.diagnostics）",
    }
}

fn python_available() -> bool {
    let bin = if cfg!(windows) { "python" } else { "python3" };
    Command::new(bin)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn temp_case_root(seq: usize) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "yuheng-eval-{}-{}-{}",
        std::process::id(),
        now_ms(),
        seq
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn run_builtin_case(case: Builtin, seq: usize) -> CaseResult {
    let root = temp_case_root(seq);
    let result = match case {
        Builtin::Single {
            spec,
            prepare,
            verify,
        } => {
            if let Some(prep) = prepare {
                prep(&root);
            }
            let started = Instant::now();
            let a = json_obj_to_args(&spec.args);
            let res = crate::tools::call(&root, &spec.tool, &a);
            let mut problems = check_expect(&res, &spec.expect);
            if problems.is_none() {
                if let Some(v) = verify {
                    if let Err(e) = v(&root) {
                        problems = Some(e);
                    }
                }
            }
            finish(&spec, started, problems)
        }
        Builtin::PdfRoundtrip => {
            let spec = CaseSpec {
                id: "doc_pdf_roundtrip".into(),
                title: "doc.render PDF → doc.read 中文往返".into(),
                tool: "doc.render → doc.read".into(),
                args: Json::obj(),
                expect: Json::obj(),
            };
            let started = Instant::now();
            let md = "# 评测报告\n\n中文往返测试 eval-roundtrip。\n";
            let r1 = crate::tools::call(
                &root,
                "doc.render",
                &hm(&[("path", "out/eval.pdf"), ("content", md)]),
            );
            let problems = match r1 {
                Err(e) => Some(format!("doc.render 失败 [{}] {}", e.code, e.message)),
                Ok(_) => match crate::tools::call(&root, "doc.read", &hm(&[("path", "out/eval.pdf")])) {
                    Err(e) => Some(format!("doc.read 失败 [{}] {}", e.code, e.message)),
                    Ok(v) => {
                        let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                        let mut p: Vec<String> = Vec::new();
                        if !text.contains("评测报告") {
                            p.push(format!("PDF 读回缺少标题「评测报告」：{}", clip(text, 120)));
                        }
                        if !text.contains("中文往返测试") {
                            p.push(format!("PDF 读回缺少正文「中文往返测试」：{}", clip(text, 120)));
                        }
                        if p.is_empty() {
                            None
                        } else {
                            Some(p.join("；"))
                        }
                    }
                },
            };
            finish(&spec, started, problems)
        }
        Builtin::PyDiagnostics => {
            let spec = CaseSpec {
                id: "python_diagnostics".into(),
                title: "Python 语法诊断（code.diagnostics）".into(),
                tool: "code.diagnostics".into(),
                args: Json::obj(),
                expect: Json::obj(),
            };
            if !python_available() {
                let _ = fs::remove_dir_all(&root);
                return CaseResult {
                    id: spec.id,
                    title: spec.title,
                    tool: spec.tool,
                    status: "skip",
                    ms: 0.0,
                    detail: "本机没有可用的 python，跳过该用例".into(),
                };
            }
            let started = Instant::now();
            let _ = fs::write(root.join("bad.py"), "def broken(:\n    pass\n");
            let res = crate::tools::call(
                &root,
                "code.diagnostics",
                &hm(&[("path", "bad.py"), ("limit", "5"), ("timeout_ms", "20000")]),
            );
            let problems = match res {
                Err(e) => Some(format!("code.diagnostics 失败 [{}] {}", e.code, e.message)),
                Ok(v) => {
                    let errors = v.get("errors").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let diags = v
                        .get("diagnostics")
                        .and_then(|x| x.as_arr())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    if errors >= 1.0 && diags >= 1 {
                        None
                    } else {
                        Some(format!(
                            "期望 bad.py 至少报 1 个语法错误，实际 errors={} diagnostics={}",
                            errors, diags
                        ))
                    }
                }
            };
            finish(&spec, started, problems)
        }
    };
    let _ = fs::remove_dir_all(&root);
    result
}

fn run_builtin_suite(filter: Option<&str>) -> Vec<CaseResult> {
    let mut out: Vec<CaseResult> = Vec::new();
    for (i, case) in builtin_cases().into_iter().enumerate() {
        if let Some(f) = filter {
            let hit = case_id(&case).to_ascii_lowercase().contains(f)
                || case_title(&case).to_ascii_lowercase().contains(f);
            if !hit {
                continue;
            }
        }
        out.push(run_builtin_case(case, i));
    }
    out
}

/* ------------------------------ 自定义套件 ------------------------------ */

fn load_suite(root: &Path, rel: &str) -> Result<Vec<CaseSpec>, ToolError> {
    let p = safe_path(root, rel)?;
    let text = fs::read_to_string(&p)
        .map_err(|e| terr("io", format!("读不到套件文件 {}：{}", rel, e)))?;
    let v = json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| terr("bad_args", format!("套件 JSON 解析失败（{}）：{}", rel, e)))?;
    let arr: &Vec<Json> = match &v {
        Json::Arr(a) => a,
        Json::Obj(_) => {
            if let Some(schema) = v.get("schema").and_then(|x| x.as_str()) {
                if !schema.starts_with("yuheng/eval-suite@") {
                    return Err(terr(
                        "bad_args",
                        format!("套件 schema 需为 {}，当前 {}", SUITE_SCHEMA, schema),
                    ));
                }
            }
            v.get("cases")
                .and_then(|x| x.as_arr())
                .ok_or_else(|| terr("bad_args", "套件对象必须包含 cases 数组（或直接传 JSON 数组）"))?
        }
        _ => {
            return Err(terr(
                "bad_args",
                "套件文件需为 JSON 数组或 {schema,cases:[...]} 对象",
            ))
        }
    };
    if arr.is_empty() {
        return Err(terr("bad_args", "套件 cases 不能为空"));
    }
    if arr.len() > MAX_CASES {
        return Err(terr(
            "bad_args",
            format!("套件用例过多（{} > 上限 {}）", arr.len(), MAX_CASES),
        ));
    }
    let mut out: Vec<CaseSpec> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        if !matches!(item, Json::Obj(_)) {
            return Err(terr("bad_args", format!("cases[{}] 必须是 JSON 对象", i)));
        }
        let tool = item
            .get("tool")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| terr("bad_args", format!("cases[{}] 缺少 tool", i)))?;
        let id = item
            .get("id")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("case_{}", i + 1));
        let title = item
            .get("title")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        let args = match item.get("args") {
            Some(Json::Obj(_)) => item.get("args").cloned().unwrap_or_else(Json::obj),
            Some(Json::Null) | None => Json::obj(),
            Some(_) => return Err(terr("bad_args", format!("cases[{}].args 必须是 JSON 对象", i))),
        };
        let expect = match item.get("expect") {
            Some(Json::Obj(_)) => item.get("expect").cloned().unwrap_or_else(Json::obj),
            Some(Json::Null) | None => Json::obj(),
            Some(_) => {
                return Err(terr(
                    "bad_args",
                    format!("cases[{}].expect 必须是 JSON 对象", i),
                ))
            }
        };
        out.push(CaseSpec {
            id,
            title,
            tool,
            args,
            expect,
        });
    }
    Ok(out)
}

/* ------------------------------ eval.run ------------------------------ */

fn read_previous(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    let mut o = Json::obj();
    o.set(
        "ran_at",
        Json::Num(v.get("ran_at").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    o.set(
        "pass_rate",
        Json::Num(v.get("pass_rate").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    for k in ["total", "passed", "failed", "skipped"] {
        o.set(k, Json::Num(v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)));
    }
    Some(o)
}

/// `eval.run`：跑内置或自定义评测套件，写报告并和上次比较。
pub fn eval_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let started = Instant::now();
    let suite_arg = arg(args, "suite");
    let filter = arg(args, "filter").map(|s| s.to_ascii_lowercase());
    let report_rel = arg(args, "report").unwrap_or(REPORT_DEFAULT);
    // 尽早校验报告路径（越界/非法路径先报错，不做无用功）
    let report_path = safe_new_path(root, report_rel)?;

    let (suite_label, results): (String, Vec<CaseResult>) = match suite_arg {
        Some(p) => {
            let cases = load_suite(root, p)?;
            let picked: Vec<CaseSpec> = cases
                .into_iter()
                .filter(|c| match &filter {
                    None => true,
                    Some(f) => {
                        c.id.to_ascii_lowercase().contains(f)
                            || c.title.to_ascii_lowercase().contains(f)
                            || c.tool.to_ascii_lowercase().contains(f)
                    }
                })
                .collect();
            if picked.is_empty() {
                return Err(terr(
                    "bad_args",
                    format!("filter「{}」没有匹配任何用例", filter.unwrap_or_default()),
                ));
            }
            let res: Vec<CaseResult> = picked.iter().map(|c| eval_case(root, c)).collect();
            (p.replace('\\', "/"), res)
        }
        None => {
            let res = run_builtin_suite(filter.as_deref());
            if res.is_empty() && filter.is_some() {
                return Err(terr(
                    "bad_args",
                    format!("filter「{}」没有匹配任何内置用例", filter.unwrap_or_default()),
                ));
            }
            ("builtin".to_string(), res)
        }
    };

    let total = results.len();
    let passed = results.iter().filter(|r| r.status == "pass").count();
    let failed = results.iter().filter(|r| r.status == "fail").count();
    let skipped = results.iter().filter(|r| r.status == "skip").count();
    let executed = total.saturating_sub(skipped);
    let pass_rate = if executed > 0 {
        round4(passed as f64 / executed as f64)
    } else {
        1.0
    };
    let duration_ms = started.elapsed().as_secs_f64() * 1000.0;

    let previous = read_previous(&report_path);
    let cases_json: Vec<Json> = results.iter().map(|r| r.to_json()).collect();
    let mut report = Json::obj();
    report.set("schema", Json::Str(REPORT_SCHEMA.into()));
    report.set("ran_at", Json::Num(now_ts()));
    report.set("suite", Json::Str(suite_label.clone()));
    report.set("total", Json::Num(total as f64));
    report.set("passed", Json::Num(passed as f64));
    report.set("failed", Json::Num(failed as f64));
    report.set("skipped", Json::Num(skipped as f64));
    report.set("pass_rate", Json::Num(pass_rate));
    report.set("duration_ms", Json::Num((duration_ms * 10.0).round() / 10.0));
    report.set("cases", Json::Arr(cases_json.clone()));

    if let Some(parent) = report_path.parent() {
        fs::create_dir_all(parent).map_err(|e| terr("io", format!("建报告目录失败：{}", e)))?;
    }
    let mut txt = report.to_pretty();
    txt.push('\n');
    fs::write(&report_path, txt).map_err(|e| terr("io", format!("写评测报告失败：{}", e)))?;

    let mut out = report;
    out.set("ok", Json::Bool(failed == 0 && passed > 0));
    out.set("report_path", Json::Str(report_rel.replace('\\', "/")));
    if let Some(prev) = previous {
        let prev_rate = prev.get("pass_rate").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let delta = round4(pass_rate - prev_rate);
        out.set("delta_pass_rate", Json::Num(delta));
        out.set(
            "trend",
            Json::Str(if delta > 0.0 {
                "up".into()
            } else if delta < 0.0 {
                "down".into()
            } else {
                "same".into()
            }),
        );
        out.set("previous", prev);
    }
    Ok(out)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-eval-root-{}-{}-{}",
            tag,
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn builtin_suite_passes_and_writes_report() {
        let root = tmp_root("builtin");
        let out = eval_run(&root, &HashMap::new()).unwrap();
        assert_eq!(out.get("suite").and_then(|x| x.as_str()), Some("builtin"));
        assert_eq!(out.get("failed").and_then(|x| x.as_f64()), Some(0.0));
        let passed = out.get("passed").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let skipped = out.get("skipped").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let total = out.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0);
        assert!(passed >= 6.0, "内置用例至少应通过 6 条，实际 {}", passed);
        assert_eq!(passed + skipped, total);
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("pass_rate").and_then(|x| x.as_f64()), Some(1.0));
        // 每条用例的结果结构
        let cases = out.get("cases").and_then(|x| x.as_arr()).unwrap();
        assert!(cases.iter().any(|c| c.get("id").and_then(|x| x.as_str()) == Some("doc_pdf_roundtrip")));
        for c in cases {
            for k in ["id", "title", "tool", "ok", "skipped", "ms", "detail"] {
                assert!(c.get(k).is_some(), "case 缺字段 {}：{}", k, c.to_compact());
            }
        }
        // 报告落盘且可再次解析
        let rp = root.join(REPORT_DEFAULT);
        assert!(rp.is_file(), "应写出默认报告 {}", REPORT_DEFAULT);
        let saved = json::parse(&fs::read_to_string(&rp).unwrap()).unwrap();
        assert_eq!(saved.get("schema").and_then(|x| x.as_str()), Some(REPORT_SCHEMA));
        assert_eq!(saved.get("passed").and_then(|x| x.as_f64()), Some(passed));
        // 第一次没有 previous
        assert!(out.get("previous").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_suite_grades_failures_and_compares_with_previous() {
        let root = tmp_root("custom");
        fs::write(root.join("note.md"), "hello-eval-world\n").unwrap();
        let suite = r#"{
  "schema": "yuheng/eval-suite@1",
  "cases": [
    {"id":"read_ok","title":"读文件成功","tool":"fs.read","args":{"path":"note.md"},"expect":{"ok":true,"contains":"hello-eval-world","keys":["content","size"]}},
    {"id":"read_bad_expect","tool":"fs.read","args":{"path":"note.md"},"expect":{"contains":"不存在的关键字"}},
    {"id":"guard","title":"越界被拒","tool":"fs.read","args":{"path":"../secret.txt"},"expect":{"ok":false,"error_code":"path"}}
  ]
}"#;
        fs::write(root.join("suite.json"), suite).unwrap();
        let out = eval_run(
            &root,
            &hm(&[("suite", "suite.json"), ("report", ".yuheng/eval/custom.json")]),
        )
        .unwrap();
        assert_eq!(out.get("suite").and_then(|x| x.as_str()), Some("suite.json"));
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(out.get("passed").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(out.get("failed").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out.get("skipped").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(out.get("pass_rate").and_then(|x| x.as_f64()), Some(round4(2.0 / 3.0)));
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(false));
        let cases = out.get("cases").and_then(|x| x.as_arr()).unwrap();
        let bad = cases
            .iter()
            .find(|c| c.get("id").and_then(|x| x.as_str()) == Some("read_bad_expect"))
            .unwrap();
        assert_eq!(bad.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert!(bad
            .get("detail")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("contains"));
        let guard = cases
            .iter()
            .find(|c| c.get("id").and_then(|x| x.as_str()) == Some("guard"))
            .unwrap();
        assert_eq!(guard.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert!(root.join(".yuheng/eval/custom.json").is_file());

        // 第二次：修好套件只剩 2 条通过 → previous 对比 + delta
        let suite2 = r#"[{"id":"read_ok","tool":"fs.read","args":{"path":"note.md"},"expect":{"contains":"hello-eval-world"}},
            {"id":"guard","tool":"fs.read","args":{"path":"../secret.txt"},"expect":{"ok":false,"error_code":"path"}}]"#;
        fs::write(root.join("suite2.json"), suite2).unwrap();
        let out2 = eval_run(
            &root,
            &hm(&[
                ("suite", "suite2.json"),
                ("report", ".yuheng/eval/custom.json"),
                ("filter", "read_ok"),
            ]),
        )
        .unwrap();
        // filter 只剩 read_ok 一条
        assert_eq!(out2.get("total").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out2.get("passed").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out2.get("pass_rate").and_then(|x| x.as_f64()), Some(1.0));
        let prev = out2.get("previous").expect("第二次应带 previous");
        assert_eq!(prev.get("passed").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(prev.get("failed").and_then(|x| x.as_f64()), Some(1.0));
        assert!(out2.get("delta_pass_rate").and_then(|x| x.as_f64()).unwrap() > 0.0);
        assert_eq!(out2.get("trend").and_then(|x| x.as_str()), Some("up"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn builtin_filter_and_bad_inputs_are_explicit() {
        let root = tmp_root("filter");
        let out = eval_run(&root, &hm(&[("filter", "doc_pdf")])).unwrap();
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(1.0));
        let only = &out.get("cases").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(only.get("id").and_then(|x| x.as_str()), Some("doc_pdf_roundtrip"));
        assert_eq!(only.get("ok").and_then(|x| x.as_bool()), Some(true));

        // filter 没命中 → bad_args
        let e = eval_run(&root, &hm(&[("filter", "no-such-case")])).unwrap_err();
        assert_eq!(e.code, "bad_args");
        // 套件不存在 / 非法 JSON / 越界 / 空 cases
        let e = eval_run(&root, &hm(&[("suite", "missing.json")])).unwrap_err();
        assert_eq!(e.code, "path");
        fs::write(root.join("bad.json"), "{not json").unwrap();
        let e = eval_run(&root, &hm(&[("suite", "bad.json")])).unwrap_err();
        assert_eq!(e.code, "bad_args");
        fs::write(root.join("empty.json"), "[]").unwrap();
        let e = eval_run(&root, &hm(&[("suite", "empty.json")])).unwrap_err();
        assert!(e.message.contains("不能为空"));
        fs::write(root.join("notool.json"), r#"[{"id":"x","args":{}}]"#).unwrap();
        let e = eval_run(&root, &hm(&[("suite", "notool.json")])).unwrap_err();
        assert!(e.message.contains("tool"));
        // 报告路径越界被拒
        let e = eval_run(&root, &hm(&[("report", "../escape.json")])).unwrap_err();
        assert_eq!(e.code, "path");
        let _ = fs::remove_dir_all(&root);
    }
}
