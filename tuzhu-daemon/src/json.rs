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
}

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

    fn object(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items: Vec<(String, Json)> = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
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
                    break;
                }
                _ => return Err(format!("JSON 对象未闭合，位置 {}", self.i)),
            }
        }
        Ok(Json::Obj(items))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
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
        while let Some(c) = self.peek() {
            let ok = c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.' || c == b'e' || c == b'E';
            if !ok {
                break;
            }
            self.i += 1;
        }
        if start == self.i {
            return Err(format!("JSON 非法值，位置 {}", self.i));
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
        o.set("名称", Json::Str("图铸".into()));
        let s = o.to_compact();
        let back = parse(&s).unwrap();
        assert_eq!(back.get("名称").unwrap().as_str(), Some("图铸"));
    }
}
