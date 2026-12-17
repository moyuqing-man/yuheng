//! 插件 CLI：既给内核用（`describe` / `call` / `worker`），也给人工用
//! （`gates` / `bench` / `chain` / `projects`），这些领域命令不再进内核。

use std::collections::HashMap;
use std::io::Read;

use yuheng_daemon::json::{self, Json};

use crate::{chainrun, registry, tools};

pub fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut root = yuheng_daemon::legacy::env_var("ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")));
    let mut as_json = false;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--root" => {
                i += 1;
                if i < argv.len() {
                    root = std::path::PathBuf::from(&argv[i]);
                } else {
                    eprintln!("--root 需要一个目录");
                    return 2;
                }
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            "-V" | "--version" => {
                println!("yuheng-drone {}（插件）", env!("CARGO_PKG_VERSION"));
                return 0;
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    root = norm_root(root);
    yuheng_daemon::legacy::migrate(&root);
    if rest.is_empty() {
        print_help();
        return 0;
    }

    let cmd = rest[0].as_str();
    let (flags, pos) = parse_flags(&rest[1..]);
    match cmd {
        "describe" => {
            // 内核唯一依赖的发现协议：输出必须是 yuheng/plugin@1
            println!("{}", registry::describe().to_compact());
            0
        }
        "call" => {
            let name = match pos.first() {
                Some(n) => n.as_str(),
                None => {
                    eprintln!("用法: yuheng-drone call <tool> [--arg k=v]（参数也可用 stdin JSON）");
                    return 2;
                }
            };
            let mut a = flags.clone();
            a.remove("root");
            a.remove("json");
            // 内核把参数 JSON 走 stdin 传进来，命令行 --k v 作为补充
            if let Some(from_stdin) = read_stdin_args() {
                for (k, v) in from_stdin {
                    a.insert(k, v);
                }
            }
            match tools::call(&root, name, &a) {
                Ok(v) => {
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(true));
                    o.set("data", v);
                    println!("{}", o.to_compact());
                    0
                }
                Err(e) => {
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(false));
                    let mut err = Json::obj();
                    err.set("code", Json::Str(e.code.into()));
                    err.set("message", Json::Str(e.message));
                    o.set("error", err);
                    println!("{}", o.to_compact());
                    1
                }
            }
        }
        "worker" => {
            // 内核 chain.run 起的独立进程：跑完自己退出
            match chainrun::worker(&root, &flags) {
                Ok(_) => 0,
                Err(e) => {
                    eprintln!("[worker] {}: {}", e.code, e.message);
                    1
                }
            }
        }
        "tools" => {
            if as_json {
                println!("{}", yuheng_daemon::spec::tools_json(registry::TOOLS).to_compact());
            } else {
                println!("{:<18} {:<8} {:<10} {}", "TOOL", "GROUP", "SAFETY", "SUMMARY");
                for t in registry::TOOLS {
                    println!("{:<18} {:<8} {:<10} {}", t.name, t.group, t.safety.code(), t.summary);
                }
                println!("\n共 {} 个领域工具", registry::TOOLS.len());
            }
            0
        }
        "projects" => projects(&root, as_json),
        "gates" => {
            let mut a = HashMap::new();
            if let Some(p) = flags.get("project") {
                a.insert("project".to_string(), p.clone());
            }
            match tools::call(&root, "gates.list", &a) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else {
                        print_gates(&v);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "bench" => {
            let mut a = HashMap::new();
            if let Some(c) = flags.get("case") {
                a.insert("case".to_string(), c.clone());
            }
            let scene = flags.contains_key("scene");
            let tool = if scene { "bench.scene" } else { "bench.report" };
            match tools::call(&root, tool, &a) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else if scene {
                        print_scene(&v);
                    } else {
                        print_bench(&v);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "chain" => chain_cmd(&root, pos.first().map(|s| s.as_str()).unwrap_or(""), &flags, as_json),
        "fw" => fw_cmd(&root, pos.first().map(|s| s.as_str()).unwrap_or(""), &flags, as_json),
        "doctor" => {
            let mut a = HashMap::new();
            a.insert("root".to_string(), root.display().to_string());
            match tools::call(&root, "env.doctor", &a) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else {
                        print_env_doctor(&v);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        other => {
            eprintln!("未知命令: {}", other);
            print_help();
            2
        }
    }
}

fn chain_cmd(
    root: &std::path::Path,
    sub: &str,
    flags: &HashMap<String, String>,
    as_json: bool,
) -> i32 {
    match sub {
        "run" => {
            let blocking = flags.contains_key("wait");
            let mut a = flags.clone();
            a.remove("wait");
            let r = if blocking {
                chainrun::chain_run_cli(root, &a)
            } else {
                chainrun::chain_run(root, &a)
            };
            match r {
                Ok(v) => {
                    emit(&v, as_json);
                    if blocking {
                        match tools::call(root, "chain.state", &a) {
                            Ok(st) => {
                                if !as_json {
                                    print_chain_state(&st);
                                }
                                0
                            }
                            Err(e) => fail(&e),
                        }
                    } else {
                        0
                    }
                }
                Err(e) => fail(&e),
            }
        }
        "state" => match tools::call(root, "chain.state", flags) {
            Ok(v) => {
                if as_json {
                    println!("{}", v.to_compact());
                } else {
                    print_chain_state(&v);
                }
                0
            }
            Err(e) => fail(&e),
        },
        "stream" => match tools::call(root, "chain.stream", flags) {
            Ok(v) => {
                emit(&v, as_json);
                0
            }
            Err(e) => fail(&e),
        },
        "cancel" => match tools::call(root, "chain.cancel", flags) {
            Ok(v) => {
                emit(&v, as_json);
                0
            }
            Err(e) => fail(&e),
        },
        "audit" => match tools::call(root, "chain.audit", flags) {
            Ok(v) => {
                emit(&v, as_json);
                0
            }
            Err(e) => fail(&e),
        },
        _ => {
            eprintln!(
                "用法: yuheng-drone chain run [--mode audit|all] [--run runs/x] [--fast] [--wait]\n\
                 yuheng-drone chain state [--mode] [--run]\n\
                 yuheng-drone chain stream [--mode] [--run] [--offset N]\n\
                 yuheng-drone chain cancel\n\
                 yuheng-drone chain audit --run runs/x [--fast]"
            );
            2
        }
    }
}

fn fw_cmd(
    root: &std::path::Path,
    sub: &str,
    flags: &HashMap<String, String>,
    as_json: bool,
) -> i32 {
    let tool = match sub {
        "doctor" => "fwlab.doctor",
        "targets" => "fwlab.targets",
        "scan" => "fwlab.scan",
        "build" => "fwlab.build",
        "identify" => "fwlab.identify",
        "prepare" => "fwlab.prepare",
        "board" => "fwlab.board",
        "run" => "fwlab.run",
        "status" => "fwlab.status",
        "log" => "fwlab.log",
        "cancel" => "fwlab.cancel",
        "report" => "fwlab.report",
        _ => {
            eprintln!(
                "用法: yuheng-drone fw doctor|targets|scan|build|identify|prepare|board|run|status|log|cancel|report [flags]\n\
                 例: fw run --target atl-fc405 --mode visual --work work/atlas4\n\
                 默认后台；加 --wait 等待终态。真实 flash 还需 --physical-confirm 与一次性审批。"
            );
            return 2;
        }
    };
    // 人工 CLI 沿用 Python 风格的 --task-id；工具协议内部字段是 task_id。
    let mut args = flags.clone();
    if let Some(value) = args.remove("task-id") {
        args.insert("task_id".to_string(), value);
    }
    match tools::call(root, tool, &args) {
        Ok(v) => {
            emit(&v, as_json);
            0
        }
        Err(e) => fail(&e),
    }
}

fn projects(root: &std::path::Path, as_json: bool) -> i32 {
    let dir = root.join("deliverables");
    let mut rows: Vec<(String, Json)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            if !ent.path().is_dir() {
                continue;
            }
            if !ent.path().join("chain_report.json").is_file() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let mut a = HashMap::new();
            a.insert("project".to_string(), name.clone());
            if let Ok(v) = tools::call(root, "project.status", &a) {
                rows.push((name, v));
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    if as_json {
        let mut arr = Vec::new();
        for (name, v) in rows {
            let mut o = Json::obj();
            o.set("name", Json::Str(name));
            o.set("status", v);
            arr.push(o);
        }
        println!("{}", Json::Arr(arr).to_compact());
    } else {
        for (name, v) in &rows {
            let pass = v.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            let gates = v.get("gates").map(|x| x.len()).unwrap_or(0);
            println!(
                "{:<18} {:<5} 门禁 {} 项  {}",
                name,
                if pass { "PASS" } else { "FAIL" },
                gates,
                v.get("product").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
        if rows.is_empty() {
            println!("deliverables/ 下没有找到 chain_report.json");
        }
    }
    0
}

fn read_stdin_args() -> Option<HashMap<String, String>> {
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf).ok()?;
    if buf.trim().is_empty() {
        return None;
    }
    let v = json::parse(buf.trim()).ok()?;
    let mut m = HashMap::new();
    if let Json::Obj(kv) = v {
        for (k, val) in kv {
            let s = match val {
                Json::Str(s) => s,
                Json::Bool(b) => if b { "true".into() } else { "false".into() },
                Json::Num(n) => format!("{}", n),
                Json::Null => String::new(),
                other => other.to_compact(),
            };
            m.insert(k, s);
        }
    }
    Some(m)
}

fn norm_root(p: std::path::PathBuf) -> std::path::PathBuf {
    let p = p.canonicalize().unwrap_or(p);
    let s = p.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() > 2 && rest.as_bytes().get(1) == Some(&b':') {
            return std::path::PathBuf::from(rest);
        }
    }
    p
}

fn parse_flags(items: &[String]) -> (HashMap<String, String>, Vec<String>) {
    let mut map = HashMap::new();
    let mut pos = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let a = &items[i];
        if let Some(stripped) = a.strip_prefix("--") {
            if let Some((k, v)) = stripped.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            } else if i + 1 < items.len() && !items[i + 1].starts_with("--") {
                map.insert(stripped.to_string(), items[i + 1].clone());
                i += 1;
            } else {
                map.insert(stripped.to_string(), "true".to_string());
            }
        } else {
            pos.push(a.clone());
        }
        i += 1;
    }
    (map, pos)
}

fn emit(v: &Json, as_json: bool) {
    if as_json {
        println!("{}", v.to_compact());
    } else {
        println!("{}", v.to_pretty());
    }
}

fn fail(e: &tools::ToolError) -> i32 {
    eprintln!("[{}] {}", e.code, e.message);
    1
}

fn print_env_doctor(v: &Json) {
    println!("项目根: {}", v.get("root").and_then(|x| x.as_str()).unwrap_or("-"));
    if let Some(py) = v.get("python") {
        println!(
            "Python: {}  ({})",
            py.get("version").and_then(|x| x.as_str()).unwrap_or("-"),
            py.get("cmd").and_then(|x| x.as_str()).unwrap_or("-")
        );
    }
    println!("\n脚本:");
    if let Some(rows) = v.get("scripts").and_then(|x| x.as_arr()) {
        for r in rows {
            println!(
                "  {} {:<60}",
                if r.get("exists").and_then(|x| x.as_bool()).unwrap_or(false) { "OK  " } else { "MISS" },
                r.get("name").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
    println!("\n报告:");
    if let Some(rows) = v.get("reports").and_then(|x| x.as_arr()) {
        for r in rows {
            println!(
                "  {} {:<52} {}",
                if r.get("exists").and_then(|x| x.as_bool()).unwrap_or(false) { "OK  " } else { "MISS" },
                r.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                r.get("path").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
}

fn print_gates(v: &Json) {
    let pass = v.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
    println!(
        "门禁总览: {}  span={}",
        if pass { "PASS" } else { "FAIL" },
        v.get("span").and_then(|x| x.as_str()).unwrap_or("-")
    );
    if let Some(c) = v.get("counts") {
        println!(
            "  gates={} pass={} fail={}",
            c.get("gates").and_then(|x| x.as_f64()).unwrap_or(0.0),
            c.get("pass").and_then(|x| x.as_f64()).unwrap_or(0.0),
            c.get("fail").and_then(|x| x.as_f64()).unwrap_or(0.0)
        );
    }
    println!("\n{:<5} {:<6} {:<8} {}", "ID", "STATUS", "SEVERITY", "NAME");
    if let Some(rows) = v.get("entries").and_then(|x| x.as_arr()) {
        for r in rows {
            println!(
                "{:<5} {:<6} {:<8} {}",
                r.get("id").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("status").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("severity").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("name").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
}

fn print_bench(v: &Json) {
    if let Some(s) = v.get("summary") {
        println!(
            "试验台: {}  hard {}/{}  soft {}/{}  measured={}",
            if s.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) { "PASS" } else { "FAIL" },
            s.get("hard_pass").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("hard_total").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("soft_pass").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("soft_total").and_then(|x| x.as_f64()).unwrap_or(0.0),
            s.get("measured").and_then(|x| x.as_bool()).unwrap_or(false)
        );
    }
    if let Some(scope) = v.get("scope").and_then(|x| x.as_str()) {
        println!("范围: {}", scope);
    }
    println!("\n{:<6} {:<10} {:<18} {:>9}  {}", "ID", "MODEL", "TIER", "RESID%", "OBJECT");
    if let Some(rows) = v.get("cases").and_then(|x| x.as_arr()) {
        for c in rows {
            println!(
                "{:<6} {:<10} {:<18} {:>9.2}  {}",
                c.get("id").and_then(|x| x.as_str()).unwrap_or("-"),
                c.get("model").and_then(|x| x.as_str()).unwrap_or("-"),
                c.get("tier").and_then(|x| x.as_str()).unwrap_or("-"),
                c.get("max_abs_residual_pct").and_then(|x| x.as_f64()).unwrap_or(0.0),
                c.get("object").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
}

fn print_scene(v: &Json) {
    println!(
        "3D 试验台场景: {} 个  ({})",
        v.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0),
        v.get("generated_at").and_then(|x| x.as_str()).unwrap_or("-")
    );
    if let Some(scope) = v.get("scope").and_then(|x| x.as_str()) {
        println!("范围: {}", scope);
    }
    if let Some(scenes) = v.get("scenes").and_then(|x| x.as_arr()) {
        for s in scenes {
            println!(
                "\n{}  {:<10} {}",
                s.get("id").and_then(|x| x.as_str()).unwrap_or("-"),
                s.get("kind").and_then(|x| x.as_str()).unwrap_or("-"),
                s.get("title").and_then(|x| x.as_str()).unwrap_or("")
            );
            let nodes = s.get("nodes").map(|x| x.len()).unwrap_or(0);
            let (mut pass, mut failn) = (0, 0);
            let mut rows: Vec<String> = Vec::new();
            if let Some(cs) = s.get("checks").and_then(|x| x.as_arr()) {
                for c in cs {
                    if c.get("status").and_then(|x| x.as_str()) == Some("pass") {
                        pass += 1;
                    } else {
                        failn += 1;
                    }
                }
            }
            if let Some(ps) = s.get("probes").and_then(|x| x.as_arr()) {
                for p in ps {
                    rows.push(format!(
                        "{}={}{}",
                        p.get("label").and_then(|x| x.as_str()).unwrap_or("-"),
                        p.get("value").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        if p.get("unit").and_then(|x| x.as_str()).unwrap_or("").is_empty() {
                            "".to_string()
                        } else {
                            format!(" {}", p.get("unit").and_then(|x| x.as_str()).unwrap_or(""))
                        }
                    ));
                }
            }
            println!("  节点 {}  判据 过{}/未过{}  探针 {}", nodes, pass, failn, rows.join("  "));
        }
    }
}

fn print_chain_state(v: &Json) {
    println!(
        "链路: {} · {}  状态={}  进度={}%  {}",
        v.get("mode").and_then(|x| x.as_str()).unwrap_or("-"),
        v.get("run").and_then(|x| x.as_str()).unwrap_or("-"),
        if v.get("running").and_then(|x| x.as_bool()).unwrap_or(false) { "running" } else { "idle" },
        v.get("progress_pct").and_then(|x| x.as_f64()).unwrap_or(0.0),
        v.get("note").and_then(|x| x.as_str()).unwrap_or("")
    );
    if let Some(rows) = v.get("gates").and_then(|x| x.as_arr()) {
        for g in rows {
            println!(
                "  {:<4} {:<8} {:<8} violations={}",
                g.get("id").and_then(|x| x.as_str()).unwrap_or("-"),
                g.get("status").and_then(|x| x.as_str()).unwrap_or("-"),
                g.get("severity").and_then(|x| x.as_str()).unwrap_or("-"),
                g.get("violations").and_then(|x| x.as_f64()).unwrap_or(0.0)
            );
        }
    }
    if let Some(lines) = v.get("lines").and_then(|x| x.as_arr()) {
        if !lines.is_empty() {
            println!("\n日志尾:");
            for l in lines.iter().rev().take(8).collect::<Vec<_>>().into_iter().rev() {
                println!("  {}", l.as_str().unwrap_or(""));
            }
        }
    }
}

fn print_help() {
    println!(
        r#"yuheng-drone {} — 无人机交付链插件

用法:
  yuheng-drone [--root DIR] [--json] <command> [args]

内核协议（内核自动调用）:
  describe                       输出 yuheng/plugin@1 描述（工具 + 路由）
  call <tool> [--arg k=v]        执行工具；参数也可用 stdin JSON
  worker --mode --run ...        独立 worker：真跑 chain/run_chain.py

人工命令:
  tools                          列出领域工具
  doctor                         环境自检：Python / 脚本 / 报告
  projects                       列出 deliverables 下的项目
  gates [--project P]            门禁链路与统计
  bench [--case BC-01]           3D 试验台案例与残差
  bench --scene [--case BC-01]   3D 场景数据（几何/运动/探针/判据）
  chain run [--mode all] [--run runs/<name>] [--wait]
                                 起链路（默认独立 worker；--wait 前台跑完）
  chain state [--mode] [--run]   读真实运行态
  chain stream [--mode] [--run] [--offset N]
                                 日志增量（内核 /events 用）
  chain cancel                   取消当前链路
  chain audit --run runs/x       调 Python 跑一次只读审计
  fw doctor|targets|scan         固件工具/目标/硬件只读探测
  fw run --target ID --mode visual|simulate|flash [--wait]
                                 创建 fwlab 任务（默认后台；真实 flash 需审批）
  fw status [--task-id ID]       任务状态；fw log --task-id ID [--offset N]
  fw report [--task-id ID|--target ID]
  version

项目根默认: {}（可用 --root 或 YUHENG_ROOT 覆盖）
"#,
        env!("CARGO_PKG_VERSION"),
        std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| ".".into())
    );
}
