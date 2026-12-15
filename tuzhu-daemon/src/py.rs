//! Python 桥：只负责“起进程、收 JSON”，不重写任何科学计算脚本。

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

fn candidates() -> Vec<Vec<&'static str>> {
    vec![vec!["python"], vec!["py", "-3"], vec!["python3"]]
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

/// 跑 Python 脚本；先试 python，再试 py -3。
pub fn run_script(root: &Path, script: &Path, args: &[&str], timeout_secs: u64) -> Result<RunOut, String> {
    let mut last_err = String::new();
    for cand in candidates() {
        let mut cmd = Command::new(cand[0]);
        for extra in &cand[1..] {
            cmd.arg(*extra);
        }
        cmd.arg(script)
            .args(args)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("无法启动 {}: {}", cand.join(" "), e);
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
            interpreter: cand.join(" "),
        });
    }
    Err(if last_err.is_empty() {
        "未找到 Python（试过 python / py -3 / python3）".to_string()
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
    fn pick_last_object() {
        let s = "log line\n{\"a\":1}\n{\"pass\":true,\"x\":{\"y\":2}}\n";
        assert_eq!(last_json(s).unwrap(), "{\"pass\":true,\"x\":{\"y\":2}}");
    }
}
