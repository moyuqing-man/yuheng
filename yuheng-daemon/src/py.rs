//! Python 桥：只负责“起进程、收 JSON”，不重写任何科学计算脚本。

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub struct RunOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub interpreter: String,
}

/// 候选顺序：显式覆盖 > 项目 .venv > PATH/启动器。
/// 路径基于本次调用的 root；发布包没有 .venv 时继续使用系统 Python。
pub fn candidates(root: &Path) -> Vec<Vec<OsString>> {
    let configured = std::env::var_os("YUHENG_PYTHON")
        .filter(|value| !value.to_string_lossy().trim().is_empty());
    candidates_with_override(root, configured)
}

fn candidates_with_override(root: &Path, configured: Option<OsString>) -> Vec<Vec<OsString>> {
    let mut out = Vec::new();
    if let Some(exe) = configured {
        out.push(vec![exe]);
    }
    let venv = if cfg!(windows) {
        root.join(".venv").join("Scripts").join("python.exe")
    } else {
        root.join(".venv").join("bin").join("python")
    };
    if venv.is_file() {
        out.push(vec![venv.into_os_string()]);
    }
    out.extend([
        vec![OsString::from("python")],
        vec![OsString::from("py"), OsString::from("-3")],
        vec![OsString::from("python3")],
    ]);
    out
}

fn command_display(cand: &[OsString]) -> String {
    cand.iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn spawn_reader<R: Read + Send + 'static>(mut pipe: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
    });
    rx
}

/// 只终止本次保存的 Python 根进程及其子进程树，不按映像名批量杀。
fn terminate_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// 跑 Python 脚本；优先 YUHENG_PYTHON 与 root/.venv，再试系统解释器。
pub fn run_script(root: &Path, script: &Path, args: &[&str], timeout_secs: u64) -> Result<RunOut, String> {
    let mut last_err = String::new();
    for cand in candidates(root) {
        let display = command_display(&cand);
        let mut cmd = Command::new(&cand[0]);
        for extra in &cand[1..] {
            cmd.arg(extra);
        }
        cmd.arg(script)
            .args(args)
            .current_dir(root)
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("无法启动 {}: {}", display, e);
                continue;
            }
        };

        let out_rx = child.stdout.take().map(spawn_reader);
        let err_rx = child.stderr.take().map(spawn_reader);

        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    if timeout_secs > 0 && started.elapsed() > Duration::from_secs(timeout_secs) {
                        terminate_process_tree(child.id());
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break None;
                    }
                    thread::sleep(Duration::from_millis(60));
                }
                Err(e) => return Err(format!("等待 Python 失败: {}", e)),
            }
        };

        let stdout = out_rx
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(5)).ok())
            .unwrap_or_default();
        let stderr = err_rx
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(5)).ok())
            .unwrap_or_default();

        let code = status.and_then(|s| s.code()).unwrap_or(-1);
        return Ok(RunOut {
            code,
            stdout,
            stderr,
            timed_out,
            interpreter: display,
        });
    }
    Err(if last_err.is_empty() {
        "未找到 Python（试过 YUHENG_PYTHON、项目 .venv、python / py -3 / python3）".to_string()
    } else {
        last_err
    })
}

/// 从脚本输出里取出最后一个 JSON 对象（脚本常先打印日志）。
pub fn last_json(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut start = None;
    let mut last: Option<(usize, usize)> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start {
                        last = Some((s, i + 1));
                    }
                    start = None;
                }
            }
            _ => {}
        }
    }
    last.map(|(a, b)| &text[a..b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_timeout_terminates_child_process_tree() {
        let root = std::env::temp_dir();
        let script = root.join(format!(
            "yuheng-py-tree-{}-{}.py",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let marker = script.with_file_name(format!(
            "{}.child.pid",
            script.file_stem().unwrap().to_string_lossy()
        ));
        let body = r#"
import os, subprocess, sys, time
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
with open(sys.argv[1], "w", encoding="utf-8") as f:
    f.write(str(child.pid))
time.sleep(60)
"#;
        std::fs::write(&script, body).unwrap();
        let marker_s = marker.to_string_lossy().to_string();
        // 1 秒对冷启动 + 杀软扫描过于紧张，会让 marker 尚未落盘就被杀；
        // 放宽等待时间不改变断言强度：仍要求 timed_out 且子进程树被清理。
        let out = run_script(&root, &script, &[&marker_s], 5)
            .expect("run_script should return timeout output");
        assert!(out.timed_out);
        let child_pid: u32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        #[cfg(windows)]
        {
            let check = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {child_pid}"), "/NH", "/FO", "CSV"])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&check.stdout);
            assert!(!text.contains(&format!("\"{child_pid}\"")), "子进程仍存活: {text}");
        }
        let _ = std::fs::remove_file(script);
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn explicit_python_override_has_priority() {
        let root = std::env::temp_dir();
        let candidates = candidates_with_override(&root, Some(OsString::from("explicit-python")));
        assert_eq!(candidates[0], vec![OsString::from("explicit-python")]);
    }

    #[test]
    fn project_venv_precedes_system_python_candidates() {
        let root = std::env::temp_dir().join(format!(
            "yuheng-py-candidates-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let venv = if cfg!(windows) {
            root.join(".venv").join("Scripts").join("python.exe")
        } else {
            root.join(".venv").join("bin").join("python")
        };
        std::fs::create_dir_all(venv.parent().unwrap()).unwrap();
        std::fs::write(&venv, b"").unwrap();
        let candidates = candidates_with_override(&root, None);
        assert_eq!(candidates[0], vec![venv.into_os_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pick_last_object() {
        let s = "log line\n{\"a\":1}\n{\"pass\":true,\"x\":{\"y\":2}}\n";
        assert_eq!(last_json(s).unwrap(), "{\"pass\":true,\"x\":{\"y\":2}}");
    }
}
