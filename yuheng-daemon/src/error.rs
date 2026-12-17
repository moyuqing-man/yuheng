//! 统一工具错误：内核与插件都用同一个结构，跨进程时按 `{code,message}` 传递。

#[derive(Debug)]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
    /// 可选的机器可读诊断（例如 local_model 的 log_path/log_tail/suggestion）。
    pub details: Option<crate::json::Json>,
}

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ToolError {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: crate::json::Json) -> Self {
        self.details = Some(details);
        self
    }
}

impl From<String> for ToolError {
    fn from(s: String) -> Self {
        ToolError::new("process", s)
    }
}
