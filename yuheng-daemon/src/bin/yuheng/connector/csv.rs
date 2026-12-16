//! 极简 CSV 读写（RFC 4180 子集）：支持引号、转义双引号、CRLF、UTF-8 BOM。

/// 解析 CSV 文本为二维表；空行忽略；去掉 BOM。
pub fn parse(text: &str) -> Vec<Vec<String>> {
    let text = text.trim_start_matches('\u{feff}');
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => {
                in_quotes = true;
                any = true;
            }
            ',' => {
                row.push(field.trim().to_string());
                field.clear();
                any = true;
            }
            '\r' => {}
            '\n' => {
                if any || !field.trim().is_empty() {
                    row.push(field.trim().to_string());
                    rows.push(row);
                    row = Vec::new();
                    field.clear();
                    any = false;
                }
            }
            other => {
                field.push(other);
                any = true;
            }
        }
    }
    if any || !field.trim().is_empty() || !row.is_empty() {
        row.push(field.trim().to_string());
        rows.push(row);
    }
    rows.into_iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect()
}

/// 转义一个字段：含逗号/引号/换行时加双引号并把引号翻倍。
pub fn escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn line(fields: &[String]) -> String {
    fields.iter().map(|f| escape(f)).collect::<Vec<_>>().join(",")
}

/// 写整张表（含表头）；末尾换行。
pub fn write_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str(&line(headers));
    out.push_str("\r\n");
    for r in rows {
        out.push_str(&line(r));
        out.push_str("\r\n");
    }
    out
}

pub fn num_str(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    if (n.fract()).abs() < 1e-9 {
        format!("{:.0}", n)
    } else {
        let s = format!("{:.4}", n);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub fn parse_num(s: &str) -> Option<f64> {
    let cleaned: String = s
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+')
        .collect();
    if cleaned.is_empty() || cleaned == "-" || cleaned == "." {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_quotes_and_bom() {
        let t = "\u{feff}a,b,c\r\n\"x,1\",\"he said \"\"hi\"\"\",3\r\n\r\n";
        let rows = parse(t);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec!["a", "b", "c"]);
        assert_eq!(rows[1], vec!["x,1", "he said \"hi\"", "3"]);
    }

    #[test]
    fn roundtrip_escape() {
        let rows = vec![vec!["x,1".to_string(), "a\"b".to_string(), "c\nd".to_string()]];
        let s = write_table(&["h1".into(), "h2".into(), "h3".into()], &rows);
        let back = parse(&s);
        assert_eq!(back[1], rows[0]);
    }

    #[test]
    fn numbers() {
        assert_eq!(num_str(78.0), "78");
        assert_eq!(num_str(0.3), "0.3");
        assert_eq!(num_str(1.23456), "1.2346");
        assert_eq!(parse_num("¥1,234.50"), Some(1234.5));
        assert_eq!(parse_num("—"), None);
    }
}
