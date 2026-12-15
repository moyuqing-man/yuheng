//! 工具描述（spec）：内核内建工具、插件 `describe` 输出都按这套字段走。
//!
//! 字段全部是 `&'static str`：内建表直接写常量；插件描述在注册时整体 `Box::leak`
//! 成静态串，之后全进程共用一份只读表，调用方拿到的都是 `&'static ToolSpec`。

use crate::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Safety {
    /// 只读文件 / 只读报告，永远允许
    ReadOnly,
    /// 会写文件或生成产物，需要显式确认
    WritesFs,
    /// 会调用外部进程（Python 脚本等），需要显式确认
    Executes,
}

impl Safety {
    pub fn code(&self) -> &'static str {
        match self {
            Safety::ReadOnly => "read_only",
            Safety::WritesFs => "writes_fs",
            Safety::Executes => "executes",
        }
    }

    pub fn parse(s: &str) -> Safety {
        match s.trim() {
            "writes_fs" => Safety::WritesFs,
            "executes" => Safety::Executes,
            _ => Safety::ReadOnly,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ArgSpec {
    pub name: &'static str,
    pub ty: &'static str,
    pub required: bool,
    pub default: &'static str,
    pub desc: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub safety: Safety,
    pub args: &'static [ArgSpec],
    /// 返回结构的简短说明（给模型看的）
    pub returns: &'static str,
    /// 本地小模型只给 lite 工具，避免 schema 太多把提示词淹掉
    pub lite: bool,
}

impl ArgSpec {
    pub fn json(&self) -> Json {
        let mut o = Json::obj();
        o.set("name", Json::Str(self.name.into()));
        o.set("type", Json::Str(self.ty.into()));
        o.set("required", Json::Bool(self.required));
        if !self.default.is_empty() {
            o.set("default", Json::Str(self.default.into()));
        }
        o.set("desc", Json::Str(self.desc.into()));
        o
    }
}

impl ToolSpec {
    pub fn json(&self) -> Json {
        let mut o = Json::obj();
        o.set("name", Json::Str(self.name.into()));
        o.set("group", Json::Str(self.group.into()));
        o.set("summary", Json::Str(self.summary.into()));
        o.set("safety", Json::Str(self.safety.code().into()));
        o.set("returns", Json::Str(self.returns.into()));
        if self.lite {
            o.set("lite", Json::Bool(true));
        }
        let args: Vec<Json> = self.args.iter().map(|a| a.json()).collect();
        o.set("args", Json::Arr(args));
        o
    }
}

/// 把一张工具表整体转成 JSON 数组（`/tools` 与插件 `describe` 共用）。
pub fn tools_json(list: &[ToolSpec]) -> Json {
    Json::Arr(list.iter().map(|t| t.json()).collect())
}
