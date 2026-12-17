//! 极简 JSON：解析 + 输出。为了保持“零依赖、单文件可编译”，不引入 serde。

use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn obj() -> Json {
        Json::Obj(Vec::new())
    }

    pub fn set(&mut self, key: &str, val: Json) -> &mut Json {
        if let Json::Obj(items) = self {
            for kv in items.iter_mut() {
                if kv.0 == key {
                    kv.1 = val;
                    return self;
                }
            }
            items.push((key.to_string(), val));
        }
        self
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Obj(items) = self {
            items.iter().find(|kv| kv.0 == key).map(|kv| &kv.1)
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn at(&self, idx: usize) -> Option<&Json> {
        if let Json::Arr(items) = self {
            items.get(idx)
        } else {
            None
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Json::Str(s) = self {
            Some(s.as_str())
        } else {
            None
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            Json::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&Vec<Json>> {
        if let Json::Arr(items) = self {
            Some(items)
        } else {
            None
        }
    }

    pub fn as_obj(&self) -> Option<&Vec<(String, Json)>> {
        if let Json::Obj(items) = self {
            Some(items)
        } else {
            None
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn len(&self) -> usize {
        match self {
            Json::Arr(a) => a.len(),
            Json::Obj(o) => o.len(),
            _ => 0,
        }
    }

    pub fn to_compact(&self) -> String {
        let mut out = String::new();
        write_value(&mut out, self, 0, None);
        out
    }

    pub fn to_pretty(&self) -> String {
        let mut out = String::new();
        write_value(&mut out, self, 0, Some(0));
        out
    }
}

fn write_value(out: &mut String, v: &Json, indent: usize, pretty: Option<usize>) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => {
            if n.is_finite() {
                let s = format!("{}", n);
                out.push_str(&s);
            } else {
                out.push_str("null");
            }
        }
        Json::Str(s) => write_str(out, s),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(_) = pretty {
                    out.push('\n');
                    push_indent(out, indent + 1);
                }
                write_value(out, item, indent + 1, pretty);
            }
            if let Some(_) = pretty {
                out.push('\n');
                push_indent(out, indent);
            }
            out.push(']');
        }
        Json::Obj(items) => {
            if items.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, val)) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(_) = pretty {
                    out.push('\n');
                    push_indent(out, indent + 1);
                }
                write_str(out, k);
                out.push(':');
                if pretty.is_some() {
                    out.push(' ');
                }
                write_value(out, val, indent + 1, pretty);
            }
            if let Some(_) = pretty {
                out.push('\n');
                push_indent(out, indent);
            }
            out.push('}');
        }
    }
}

fn push_indent(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push_str("  ");
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn parse(text: &str) -> Result<Json, String> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
        depth: 0,
        nodes: 0,
    };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(format!("JSON 多余内容，位置 {}", p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
    nodes: usize,
}

const MAX_JSON_DEPTH: usize = 128;
/// 所有 JSON 值/容器共享的节点预算；长字符串和 base64 只算一个节点。
pub const MAX_JSON_NODES: usize = 100_000;

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c == b' ' || c == b'\n' || c == b'\r' || c == b'\t' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        self.nodes = self.nodes.checked_add(1).unwrap_or(MAX_JSON_NODES + 1);
        if self.nodes > MAX_JSON_NODES {
            return Err(format!(
                "JSON 节点/元素总数超过 {}，位置 {}",
                MAX_JSON_NODES, self.i
            ));
        }
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.lit("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.lit("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.lit("null")?;
                Ok(Json::Null)
            }
            Some(_) => self.number(),
            None => Err("JSON 意外结束".to_string()),
        }
    }

    fn lit(&mut self, word: &str) -> Result<(), String> {
        let bytes = word.as_bytes();
        if self.i + bytes.len() <= self.s.len() && &self.s[self.i..self.i + bytes.len()] == bytes {
            self.i += bytes.len();
            Ok(())
        } else {
            Err(format!("JSON 非法字面量，位置 {}", self.i))
        }
    }

    fn enter_container(&mut self) -> Result<(), String> {
        self.depth = self.depth.checked_add(1).unwrap_or(MAX_JSON_DEPTH + 1);
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!("JSON 嵌套深度超过 {} 层", MAX_JSON_DEPTH));
        }
        Ok(())
    }

    fn object(&mut self) -> Result<Json, String> {
        self.enter_container()?;
        self.i += 1;
        let mut items: Vec<(String, Json)> = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Json::Obj(items));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err(format!("JSON 对象缺少冒号，位置 {}", self.i));
            }
            self.i += 1;
            let val = self.value()?;
            items.push((key, val));
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b'}') => {
                    self.i += 1;
                    self.depth -= 1;
                    break;
                }
                _ => return Err(format!("JSON 对象未闭合，位置 {}", self.i)),
            }
        }
        Ok(Json::Obj(items))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.enter_container()?;
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Json::Arr(items));
        }
        loop {
            let val = self.value()?;
            items.push(val);
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b']') => {
                    self.i += 1;
                    self.depth -= 1;
                    break;
                }
                _ => return Err(format!("JSON 数组未闭合，位置 {}", self.i)),
            }
        }
        Ok(Json::Arr(items))
    }

    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("JSON 字符串缺少引号，位置 {}", self.i));
        }
        self.i += 1;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or_else(|| "JSON 字符串未闭合".to_string())?;
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = self.peek().ok_or_else(|| "JSON 转义不完整".to_string())?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self.take_hex4()?;
                            if let Some(ch) = char::from_u32(hex) {
                                out.push(ch);
                            }
                        }
                        other => return Err(format!("未知转义 \\{}", other as char)),
                    }
                }
                b if b < 0x20 => return Err("JSON 字符串含控制字符".to_string()),
                _ => {
                    // 按 UTF-8 逐字符还原
                    let start = self.i - 1;
                    let mut end = self.i;
                    while end < self.s.len() && (self.s[end] & 0xC0) == 0x80 {
                        end += 1;
                    }
                    let piece = std::str::from_utf8(&self.s[start..end]).map_err(|e| e.to_string())?;
                    out.push_str(piece);
                    self.i = end;
                }
            }
        }
        Ok(out)
    }

    fn take_hex4(&mut self) -> Result<u32, String> {
        if self.i + 4 > self.s.len() {
            return Err("\\u 转义不完整".to_string());
        }
        let s = std::str::from_utf8(&self.s[self.i..self.i + 4]).map_err(|e| e.to_string())?;
        let v = u32::from_str_radix(s, 16).map_err(|_| "\\u 转义不是十六进制".to_string())?;
        self.i += 4;
        Ok(v)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.i += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(format!("JSON 数字不允许前导零，位置 {}", start));
                }
            }
            Some(b'1'..=b'9') => {
                self.i += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(format!("JSON 数字缺少整数部分，位置 {}", start)),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            let fraction_start = self.i;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == fraction_start {
                return Err(format!("JSON 小数部分至少需要一位，位置 {}", self.i));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            let exponent_start = self.i;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == exponent_start {
                return Err(format!("JSON 指数至少需要一位，位置 {}", self.i));
            }
        }
        // 紧随数字的额外数字/符号/点不是合法 token，不能只解析前缀后当作多余内容。
        if matches!(self.peek(), Some(b'+' | b'.' | b'e' | b'E')) {
            return Err(format!("JSON 数字后缀非法，位置 {}", self.i));
        }
        let s = std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?;
        let n: f64 = s.parse().map_err(|_| format!("JSON 数字非法: {}", s))?;
        Ok(Json::Num(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wp0c_json_rejects_excessive_nesting_before_stack_overflow() {
        let deep = format!("{}{}", "[".repeat(256), "]".repeat(256));
        let err = parse(&deep).expect_err("超过 128 层的 JSON 必须拒绝");
        assert!(err.contains("嵌套深度"), "{err}");
        let allowed = format!("{}{}", "[".repeat(64), "]".repeat(64));
        assert!(parse(&allowed).is_ok());
    }

    #[test]
    fn wp0c_json_node_budget_rejects_large_array_early() {
        // 约 4MiB 输入、约两百万个数字；必须在节点预算处提前失败，不构建巨型 Json 树。
        let input = format!("[{}]", "0,".repeat(2 * 1024 * 1024));
        let err = parse(&input).expect_err("节点数超限必须拒绝");
        assert!(err.contains("节点"), "{err}");
        let position = err
            .rsplit_once("位置 ")
            .and_then(|(_, n)| n.parse::<usize>().ok())
            .expect("error should include position");
        assert!(position < 1024 * 1024, "failed too late: {position}");
    }

    #[test]
    fn wp0c_json_node_budget_boundary_and_large_string() {
        const MAX_NODES: usize = 100_000;
        let within = format!("[{}]", vec!["0"; MAX_NODES - 1].join(","));
        assert!(parse(&within).is_ok(), "root + {} elements should be exactly at limit", MAX_NODES - 1);
        let over = format!("[{}]", vec!["0"; MAX_NODES].join(","));
        assert!(parse(&over).is_err());
        let large_string = format!("\"{}\"", "x".repeat(4 * 1024 * 1024));
        assert!(parse(&large_string).is_ok(), "one large string is one node");
    }

    #[test]
    fn wp0c_json_numbers_follow_rfc8259() {
        for valid in ["0", "-0", "1", "-12", "0.5", "-3.25", "1e6", "1E+6", "1e-2", "10.25E+3"] {
            let v = parse(valid).unwrap_or_else(|e| panic!("{valid} should be valid: {e}"));
            assert!(v.as_f64().is_some(), "{valid}");
        }
        for invalid in ["+1", ".5", "1.", "01", "-01", "1e", "1e+", "--1", "1.2.3"] {
            assert!(parse(invalid).is_err(), "{invalid} must be rejected");
        }
        let v = parse(r#"{"n":-0.75e+2}"#).unwrap();
        assert_eq!(v.get("n").and_then(|x| x.as_f64()), Some(-75.0));
    }

    #[test]
    fn parse_nested() {
        let text = r#"{"a":1,"b":[true,null,"x\n"],"c":{"d":-2.5}}"#;
        let v = parse(text).unwrap();
        assert_eq!(v.get("a").unwrap().as_f64(), Some(1.0));
        assert_eq!(v.get("b").unwrap().len(), 3);
        assert_eq!(v.get("b").unwrap().at(2).unwrap().as_str(), Some("x\n"));
        assert_eq!(v.get("c").unwrap().get("d").unwrap().as_f64(), Some(-2.5));
    }

    #[test]
    fn roundtrip_unicode() {
        let mut o = Json::obj();
        o.set("名称", Json::Str("玉衡".into()));
        let s = o.to_compact();
        let back = parse(&s).unwrap();
        assert_eq!(back.get("名称").unwrap().as_str(), Some("玉衡"));
    }
}
