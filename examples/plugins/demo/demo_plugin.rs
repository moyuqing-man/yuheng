//! 玉衡示例插件（独立编译，零依赖）：
//!   rustc -O examples/plugins/demo/demo_plugin.rs -o plugin.exe
//! 把 plugin.exe 与 manifest.json 压成 zip，在 玉衡 控制台「插件」页安装即可。
//!
//! 协议（yuheng/plugin@1）：
//!   plugin.exe describe --json      → 输出插件描述
//!   plugin.exe call <tool> --root D → stdin 读参数 JSON，stdout 输出 {ok,data|error}
//!
//! 工具：
//!   demo.echo  {msg}  回显 msg + 运行环境（cwd / 是否禁网代理 / 权限环境变量）
//!   demo.read  {path} 如果沙箱放行才读文件（config/** 会被内核拒绝并审计）

use std::io::Read;

fn json_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// 极简取字符串字段：找 "key" 后的第一个字符串值（够 demo 用）。
fn str_field(body: &str, key: &str) -> String {
    let pat = format!("\"{}\"", key);
    let Some(i) = body.find(&pat) else { return String::new() };
    let rest = &body[i + pat.len()..];
    let Some(colon) = rest.find(':') else { return String::new() };
    let rest = rest[colon + 1..].trim_start();
    if !rest.starts_with('"') {
        return String::new();
    }
    let chars: Vec<char> = rest[1..].chars().collect();
    let mut out = String::new();
    let mut esc = false;
    for c in chars {
        if esc {
            out.push(match c { 'n' => '\n', 't' => '\t', 'r' => '\r', other => other });
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            break;
        } else {
            out.push(c);
        }
    }
    out
}

fn describe() {
    println!(
        r#"{{"schema":"yuheng/plugin@1","name":"demo.echo","version":"0.1.0","description":"示例插件：echo 回显 / read 读取（验证沙箱越权拒绝）","system_hint":"","tools":[
{{"name":"demo.echo","group":"demo","summary":"回显消息与运行环境（独立 cwd / 默认禁网代理 / 权限环境变量）","safety":"read_only","returns":"{{echo,plugin,cwd,http_proxy,perm_net,perm_exec}}","lite":true,"args":[{{"name":"msg","type":"string","required":false,"default":"hello","desc":"要回显的文字"}}]}},
{{"name":"demo.read","group":"demo","summary":"读取项目内文件（受 manifest fs 黑白名单约束；越权会被内核拒绝并审计）","safety":"read_only","returns":"{{path,bytes,head}}","lite":false,"args":[{{"name":"path","type":"string","required":true,"default":"","desc":"相对项目根的文件路径"}}]}}
],"http":[]}}"#
    );
}

fn call(tool: &str, args: &[String], body: &str) {
    if tool == "demo.echo" {
        let msg = str_field(body, "msg");
        let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        let proxy = std::env::var("HTTP_PROXY").unwrap_or_default();
        let perm_net = std::env::var("YUHENG_PERM_NET").unwrap_or_default();
        let perm_exec = std::env::var("YUHENG_PERM_EXEC").unwrap_or_default();
        println!(
            "{{\"ok\":true,\"data\":{{\"echo\":\"{}\",\"plugin\":\"demo.echo\",\"cwd\":\"{}\",\"http_proxy\":\"{}\",\"perm_net\":\"{}\",\"perm_exec\":\"{}\"}}}}",
            json_escape(&msg),
            json_escape(&cwd),
            json_escape(&proxy),
            json_escape(&perm_net),
            json_escape(&perm_exec)
        );
        return;
    }
    if tool == "demo.read" {
        let rel = str_field(body, "path");
        let mut root = String::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--root" && i + 1 < args.len() {
                root = args[i + 1].clone();
            }
            i += 1;
        }
        let p = std::path::Path::new(&root).join(&rel);
        match std::fs::read(&p) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let head: String = text.chars().take(120).collect();
                println!(
                    "{{\"ok\":true,\"data\":{{\"path\":\"{}\",\"bytes\":{},\"head\":\"{}\"}}}}",
                    json_escape(&rel),
                    bytes.len(),
                    json_escape(&head)
                );
            }
            Err(e) => println!(
                "{{\"ok\":false,\"error\":{{\"code\":\"io\",\"message\":\"读取失败: {}\"}}}}",
                json_escape(&e.to_string())
            ),
        }
        return;
    }
    println!(
        "{{\"ok\":false,\"error\":{{\"code\":\"unknown_tool\",\"message\":\"未知工具 {}\"}}}}",
        json_escape(tool)
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "describe" {
        describe();
        return;
    }
    if args[0] == "call" {
        let tool = args.get(1).cloned().unwrap_or_default();
        let mut body = String::new();
        let _ = std::io::stdin().read_to_string(&mut body);
        call(&tool, &args[2..], body.trim());
        return;
    }
    eprintln!("用法: plugin describe --json | plugin call <tool> --root <dir>");
    std::process::exit(2);
}
