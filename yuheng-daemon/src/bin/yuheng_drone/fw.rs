//! fwlab Python CLI 的受控桥：固定子命令、参数白名单、UTF-8 与超时。
//!
//! 本模块不接受可执行文件、脚本路径或任意额外 argv。真实 flash 的一次性
//! 审批由内核在调用前核销，Python 还会再次检查 physical_confirm。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::json::{self, Json};
use crate::py;
use crate::tools::ToolError;

const ALLOWED_ARGS: &[&str] = &[
    "work",
    "firmware",
    "netlist",
    "task_id",
    "target",
    "mode",
    "port",
    "probe",
    "scenario",
    "offset",
    "limit",
    "timeout",
    "wait",
    "physical_confirm",
    "erase_all",
    "package",
];

fn err(code: &'static str, message: impl Into<String>) -> ToolError {
    ToolError::new(code, message)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str())
}

fn parse_bool(value: &str) -> bool {
    !(value.eq_ignore_ascii_case("false") || value == "0" || value.eq_ignore_ascii_case("no"))
}

fn validate_args(args: &HashMap<String, String>) -> Result<(), ToolError> {
    for key in args.keys() {
        if key == "_fwlab_ticket" {
            continue; // 特殊映射：仅作为隐藏的 --approval-ticket 转发。
        }
        if key.starts_with('_') {
            continue; // 其他内核审批来源元数据不转发给 Python。
        }
        if !ALLOWED_ARGS.contains(&key.as_str()) {
            return Err(err(
                "FW_INPUT_INVALID",
                format!("fwlab 不支持参数 {key}；只允许声明的白名单字段"),
            ));
        }
    }
    if let Some(mode) = arg(args, "mode") {
        if !matches!(mode, "visual" | "simulate" | "flash") {
            return Err(err("FW_INPUT_INVALID", "mode 只能是 visual/simulate/flash"));
        }
        if mode == "flash" && arg(args, "physical_confirm").map(parse_bool) != Some(true) {
            return Err(err(
                "FW_PHYSICAL_CONFIRM_REQUIRED",
                "真实 flash 必须 physical_confirm=true，并通过一次性审批",
            ));
        }
    }
    if arg(args, "erase_all").map(parse_bool).unwrap_or(false)
        && arg(args, "physical_confirm").map(parse_bool) != Some(true)
    {
        return Err(err(
            "FW_INPUT_INVALID",
            "erase_all=true 必须同时 physical_confirm=true",
        ));
    }
    if let Some(value) = arg(args, "offset") {
        let parsed = value.parse::<i64>().unwrap_or(-1);
        if parsed < 0 {
            return Err(err("FW_INPUT_INVALID", "offset 必须是非负整数"));
        }
    }
    if let Some(value) = arg(args, "limit") {
        let parsed = value.parse::<i64>().unwrap_or(0);
        if !(1..=262144).contains(&parsed) {
            return Err(err("FW_INPUT_INVALID", "limit 必须在 1..262144 之间"));
        }
    }
    if let Some(value) = arg(args, "timeout") {
        let parsed = value.parse::<u64>().unwrap_or(0);
        if !(1..=3600).contains(&parsed) {
            return Err(err("FW_INPUT_INVALID", "timeout 必须在 1..3600 秒之间"));
        }
    }
    Ok(())
}

fn cli_script(root: &Path) -> PathBuf {
    root.join("chain").join("fwlab").join("cli.py")
}

fn command_timeout(command: &str, args: &HashMap<String, String>) -> u64 {
    match command {
        "identify" => 60,
        "build" => arg(args, "timeout")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1200)
            .saturating_add(30),
        "run" if arg(args, "wait").map(parse_bool).unwrap_or(false) => {
            // 大于 Python 任务超时 + 30 秒收尾；上限 1000 秒。
            let task_timeout = arg(args, "timeout")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or_else(|| if arg(args, "mode") == Some("simulate") {
                    90
                } else {
                    120
                });
            // Python timeout 最大 3600；桥必须给任务终态报告留足 30 秒。
            task_timeout.saturating_add(30)
        }
        "run" => 30,
        _ => 30,
    }
}

fn build_argv(command: &str, args: &HashMap<String, String>) -> Result<Vec<String>, ToolError> {
    let mut argv = vec![command.to_string(), "--json".to_string()];
    for (key, value) in args {
        if key == "_fwlab_ticket" {
            argv.push("--approval-ticket".to_string());
            argv.push(value.clone());
            continue;
        }
        if key.starts_with('_') || !ALLOWED_ARGS.contains(&key.as_str()) {
            continue;
        }
        match key.as_str() {
            // 这两个是工具层的任务标识，Python CLI 使用 --task-id。
            "task_id" => {
                argv.push("--task-id".to_string());
                argv.push(value.clone());
            }
            "wait" | "physical_confirm" | "erase_all" => {
                if parse_bool(value) {
                    argv.push(format!("--{}", key.replace('_', "-")));
                }
            }
            _ => {
                argv.push(format!("--{}", key.replace('_', "-")));
                argv.push(value.clone());
            }
        }
    }
    Ok(argv)
}

fn map_python_error(code: String, message: String) -> ToolError {
    // ToolError.code 当前是 &'static str；只对已知 FW 错误复用静态映射，
    // 未知码统一归入 FW_BACKEND_ERROR，避免泄漏动态字符串生命周期。
    let static_code: &'static str = match code.as_str() {
        "FW_LOCKED" => "FW_LOCKED",
        "FW_CANCELLED" => "FW_CANCELLED",
        "FW_TIMEOUT" => "FW_TIMEOUT",
        "FW_INPUT_MISSING" => "FW_INPUT_MISSING",
        "FW_IMAGE_MANIFEST_MISSING" => "FW_IMAGE_MANIFEST_MISSING",
        "FW_IMAGE_HASH_MISMATCH" => "FW_IMAGE_HASH_MISMATCH",
        "FW_SOURCE_DIRTY" => "FW_SOURCE_DIRTY",
        "FW_PATH_UNSAFE" => "FW_PATH_UNSAFE",
        "FW_TARGET_NOT_FOUND" => "FW_TARGET_NOT_FOUND",
        "FW_TARGET_INVALID" => "FW_TARGET_INVALID",
        "FW_PORT_NOT_FOUND" => "FW_PORT_NOT_FOUND",
        "FW_TOOL_MISSING" => "FW_TOOL_MISSING",
        "FW_TOOL_UNSUPPORTED" => "FW_TOOL_UNSUPPORTED",
        "FW_PACKAGE_PIN_UNVERIFIED" => "FW_PACKAGE_PIN_UNVERIFIED",
        "FW_BACKEND_UNAVAILABLE" => "FW_BACKEND_UNAVAILABLE",
        "FW_CHIP_MISMATCH" => "FW_CHIP_MISMATCH",
        "FW_BUILD_FAILED" => "FW_BUILD_FAILED",
        "FW_BUILD_INFO_INVALID" => "FW_BUILD_INFO_INVALID",
        "FW_WRITE_FAILED" => "FW_WRITE_FAILED",
        "FW_VERIFY_FAILED" => "FW_VERIFY_FAILED",
        "FW_RESET_FAILED" => "FW_RESET_FAILED",
        "FW_SERIAL_BUSY" => "FW_SERIAL_BUSY",
        "FW_SERIAL_OPEN_FAILED" => "FW_SERIAL_OPEN_FAILED",
        "FW_SIM_MARKER_MISSING" => "FW_SIM_MARKER_MISSING",
        "FW_BOOT_MARKER_MISSING" => "FW_BOOT_MARKER_MISSING",
        "FW_SOURCE_CURRENT_REQUIRED" => "FW_SOURCE_CURRENT_REQUIRED",
        "FW_SIM_NO_UART" => "FW_SIM_NO_UART",
        "FW_SIM_EARLY_EXIT" => "FW_SIM_EARLY_EXIT",
        "FW_PHYSICAL_CONFIRM_REQUIRED" => "FW_PHYSICAL_CONFIRM_REQUIRED",
        "FW_REPORT_INVALID" => "FW_REPORT_INVALID",
        "FW_REPORT_WRITE" => "FW_REPORT_WRITE",
        "FW_EXEC_FAILED" => "FW_EXEC_FAILED",
        "FW_INTERNAL_ERROR" => "FW_INTERNAL_ERROR",
        "FW_INPUT_INVALID" => "FW_INPUT_INVALID",
        _ => "FW_BACKEND_ERROR",
    };
    ToolError::new(static_code, format!("{code}: {message}"))
}

pub fn call(root: &Path, command: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    validate_args(args)?;
    let script = cli_script(root);
    if !script.is_file() {
        return Err(err(
            "FW_INPUT_MISSING",
            format!("chain/fwlab/cli.py 不存在: {}", script.display()),
        ));
    }
    let argv = build_argv(command, args)?;
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let timeout = command_timeout(command, args);
    let out = py::run_script(root, &script, &refs, timeout).map_err(|e| {
        err("FW_BACKEND_UNAVAILABLE", format!("无法启动 Python fwlab: {e}"))
    })?;
    if out.timed_out {
        return Err(err(
            "FW_TIMEOUT",
            format!("fwlab {command} 桥接超时（{timeout}s）"),
        ));
    }
    let text = py::last_json(&out.stdout).ok_or_else(|| {
        err(
            "FW_BACKEND_ERROR",
            format!(
                "fwlab {command} 未返回 JSON（exit={}）\n{}",
                out.code,
                out.stderr.chars().rev().take(1200).collect::<String>().chars().rev().collect::<String>()
            ),
        )
    })?;
    let envelope = json::parse(text)
        .map_err(|e| err("FW_BACKEND_ERROR", format!("fwlab JSON 解析失败: {e}")))?;
    if envelope.get("ok").and_then(Json::as_bool) == Some(true) {
        return Ok(envelope.get("data").cloned().unwrap_or(Json::obj()));
    }
    let error = envelope.get("error");
    let code = error
        .and_then(|e| e.get("code"))
        .and_then(Json::as_str)
        .unwrap_or("FW_BACKEND_ERROR")
        .to_string();
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Json::as_str)
        .unwrap_or("fwlab 返回失败")
        .to_string();
    let mut tool_error = map_python_error(code, message);
    if let Some(details) = error {
        // 保留完整结构化错误供 CLI/调试；HTTP 层目前只显示 code/message。
        tool_error.message = format!("{} | {}", tool_error.message, details.to_compact());
    }
    Err(tool_error)
}

/// 审批摘要：优先读取已有 prepare.json 的 image_set 前 12 位。
/// 尚未 prepare/manifest 时明确显示 unavailable，不猜测或补哈希。
#[cfg(test)]
fn approval_summary(root: &Path, args: &HashMap<String, String>) -> String {
    let target = arg(args, "target").unwrap_or("-");
    let mode = arg(args, "mode").unwrap_or("-");
    let mut image_set = "unavailable".to_string();
    if let Some(work) = arg(args, "work") {
        let prepare = root
            .join(work)
            .join("firmware")
            .join("fwlab")
            .join("prepare.json");
        if let Ok(text) = std::fs::read_to_string(prepare) {
            if let Ok(v) = json::parse(text.trim_start_matches('\u{feff}')) {
                if let Some(hash) = v.get("image_set_sha256").and_then(Json::as_str) {
                    image_set = hash.chars().take(12).collect();
                }
            }
        }
    }
    let port = arg(args, "port").unwrap_or("-");
    let probe = arg(args, "probe").unwrap_or("-");
    let erase_all = arg(args, "erase_all")
        .map(parse_bool)
        .unwrap_or(false);
    let mut summary = format!(
        "target={target} mode={mode} image_set={image_set} port={port} probe={probe} erase_all={erase_all}"
    );
    if erase_all {
        summary.push_str("\n警告：将全片擦除，包括现有固件与校准数据");
    }
    summary
}

/// 仅供单元测试检查 argv 白名单，不启动进程。
#[cfg(test)]
fn dry_argv(command: &str, args: &HashMap<String, String>) -> Result<Vec<String>, ToolError> {
    validate_args(args)?;
    build_argv(command, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_rejects_arbitrary_extra_parameters() {
        let mut args = HashMap::new();
        args.insert("target".into(), "atl-fc405".into());
        args.insert("python".into(), "C:/evil/python.exe".into());
        assert!(validate_args(&args).is_err());
        args.remove("python");
        args.insert("mode".into(), "visual".into());
        args.insert("wait".into(), "true".into());
        let argv = dry_argv("run", &args).unwrap();
        assert!(argv.windows(2).any(|w| w == ["--target", "atl-fc405"]));
        assert!(argv.contains(&"--wait".to_string()));
        assert!(!argv.iter().any(|x| x.contains("C:/evil")));
    }

    #[test]
    fn flash_requires_python_side_physical_confirmation() {
        let mut args = HashMap::new();
        args.insert("target".into(), "atl-fc405".into());
        args.insert("mode".into(), "flash".into());
        assert!(validate_args(&args).is_err());
        args.insert("physical_confirm".into(), "true".into());
        assert!(validate_args(&args).is_ok());
        args.insert("erase_all".into(), "true".into());
        assert!(validate_args(&args).is_ok());
        let summary = approval_summary(Path::new("."), &args);
        assert!(summary.contains("erase_all=true"));
        assert!(summary.contains("全片擦除"));
        assert!(summary.contains("image_set=unavailable"));
    }

    #[test]
    fn wait_timeout_exceeds_task_timeout_plus_30() {
        let mut args = HashMap::new();
        args.insert("wait".into(), "true".into());
        args.insert("timeout".into(), "90".into());
        assert_eq!(command_timeout("run", &args), 120);
        args.insert("timeout".into(), "3600".into());
        assert_eq!(command_timeout("run", &args), 3630);
        assert_eq!(command_timeout("identify", &args), 60);
    }
}
