//! 统一工具错误：内核与插件都用同一个结构，跨进程时按 `{code,message}` 传递。

#[derive(Debug)]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
}

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ToolError {
            code,
            message: message.into(),
        }
    }
}

impl From<String> for ToolError {
    fn from(s: String) -> Self {
        ToolError::new("process", s)
    }
}
