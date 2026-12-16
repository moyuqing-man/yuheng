//! BOM 价格模型（`bom.line@1`）读写：CSV 为本，兼容旧中文表头（参考价/待补）。
//!
//! 铁律：每个价格带 `price_source + quote_status + price_updated_at`；
//! `estimated` 不得写成 `quoted`；更新记录追加到 `.yuheng/pricing/history.jsonl`。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};

use super::super::csv;

pub const COLS: [&str; 17] = [
    "part_id",
    "name",
    "spec",
    "qty",
    "unit",
    "supplier",
    "sku",
    "url",
    "unit_price",
    "currency",
    "moq",
    "lead_time_days",
    "shipping_cny",
    "price_source",
    "quote_status",
    "price_updated_at",
    "notes",
];

#[derive(Clone, Debug, Default)]
pub struct BomRow {
    pub part_id: String,
    pub name: String,
    pub spec: String,
    pub qty: String,
    pub unit: String,
    pub supplier: String,
    pub sku: String,
    pub url: String,
    pub unit_price: String,
    pub currency: String,
    pub moq: String,
    pub lead_time_days: String,
    pub shipping_cny: String,
    pub price_source: String,
    pub quote_status: String,
    pub price_updated_at: String,
    pub notes: String,
}

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn clean_price(v: &str) -> String {
    let t = v.trim();
    if t.is_empty() || t.contains("待补") || t == "—" || t == "-" || t == "--" || t.contains("未询价") && !t.chars().any(|c| c.is_ascii_digit()) {
        String::new()
    } else {
        t.replace(',', "").trim_start_matches(['¥', '￥', '$']).to_string()
    }
}

fn canonical_of_header(h: &str) -> Option<&'static str> {
    let raw = h.trim().trim_start_matches('\u{feff}');
    let norm: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-' && *c != '/' && *c != '（' && *c != '）' && *c != '(' && *c != ')')
        .flat_map(|c| c.to_lowercase())
        .collect();
    let n = norm.as_str();
    if n == "partid" || n == "ref" || n == "件号" || n == "编号" {
        return Some("part_id");
    }
    if n == "name" || n == "名称" || n == "品名" || n == "部位" {
        return Some("name");
    }
    if n == "spec" || n == "规格" || n == "规格型号" || n == "材质" {
        return Some("spec");
    }
    if n == "qty" || n == "quantity" || n == "数量" {
        return Some("qty");
    }
    if n == "unit" || n == "单位" {
        return Some("unit");
    }
    if n == "supplier" || n == "供应商" || n == "厂商" || n == "厂家" {
        return Some("supplier");
    }
    if n == "sku" || n == "mpn" || n == "料号" || n == "型号" || n == "物料编码" {
        return Some("sku");
    }
    if n == "url" || n == "链接" || n == "商品链接" {
        return Some("url");
    }
    if n == "currency" || n == "币种" {
        return Some("currency");
    }
    if n == "moq" || n == "起订量" || n == "最小起订量" {
        return Some("moq");
    }
    if n == "leadtimedays" || n == "leadtime" || n == "交期" || n == "货期" {
        return Some("lead_time_days");
    }
    if n == "shippingcny" || n == "运费" {
        return Some("shipping_cny");
    }
    if n == "pricesource" || n == "价格来源" {
        return Some("price_source");
    }
    if n == "quotestatus" || n == "价格状态" || n == "报价状态" || n == "询价状态" {
        return Some("quote_status");
    }
    if n == "priceupdatedat" || n == "价格时间" || n == "更新时间" || n == "报价日期" || n == "价格日期" {
        return Some("price_updated_at");
    }
    if n == "notes" || n == "remark" || n == "备注" || n == "说明" || n == "价格说明" || n == "来源工艺" {
        return Some("notes");
    }
    // 单价类（注意不要吃掉「参考小计」）
    if n.starts_with("unitprice")
        || n.starts_with("参考单价")
        || n.starts_with("单价")
        || n == "价格"
        || n == "报价"
        || n == "含税单价"
    {
        return Some("unit_price");
    }
    None
}

impl BomRow {
    pub fn set_field(&mut self, key: &str, val: &str) {
        let v = val.trim().to_string();
        match key {
            "part_id" => self.part_id = v,
            "name" => self.name = v,
            "spec" => self.spec = v,
            "qty" => self.qty = v,
            "unit" => {
                if !v.is_empty() {
                    self.unit = v;
                }
            }
            "supplier" => self.supplier = v,
            "sku" => self.sku = v,
            "url" => self.url = v,
            "unit_price" => self.unit_price = clean_price(&v),
            "currency" => self.currency = v,
            "moq" => self.moq = v,
            "lead_time_days" => self.lead_time_days = v,
            "shipping_cny" => self.shipping_cny = v,
            "price_source" => self.price_source = v,
            "quote_status" => self.quote_status = v,
            "price_updated_at" => self.price_updated_at = v,
            "notes" => {
                if v.is_empty() {
                    return;
                }
                if self.notes.is_empty() {
                    self.notes = v;
                } else if self.notes != v {
                    self.notes = format!("{}；{}", self.notes, v);
                }
            }
            _ => {}
        }
    }

    pub fn to_fields(&self) -> Vec<String> {
        vec![
            self.part_id.clone(),
            self.name.clone(),
            self.spec.clone(),
            self.qty.clone(),
            self.unit.clone(),
            self.supplier.clone(),
            self.sku.clone(),
            self.url.clone(),
            self.unit_price.clone(),
            self.currency.clone(),
            self.moq.clone(),
            self.lead_time_days.clone(),
            self.shipping_cny.clone(),
            self.price_source.clone(),
            self.quote_status.clone(),
            self.price_updated_at.clone(),
            self.notes.clone(),
        ]
    }

    pub fn snapshot(&self) -> Json {
        let mut o = Json::obj();
        o.set("unit_price", Json::Str(self.unit_price.clone()));
        o.set("currency", Json::Str(if self.currency.is_empty() { "CNY".into() } else { self.currency.clone() }));
        o.set("quote_status", Json::Str(if self.quote_status.is_empty() { "unquoted".into() } else { self.quote_status.clone() }));
        o.set("price_source", Json::Str(self.price_source.clone()));
        o.set("price_updated_at", Json::Str(self.price_updated_at.clone()));
        o.set("supplier", Json::Str(self.supplier.clone()));
        o.set("moq", Json::Str(self.moq.clone()));
        o.set("lead_time_days", Json::Str(self.lead_time_days.clone()));
        o.set("sku", Json::Str(self.sku.clone()));
        o.set("url", Json::Str(self.url.clone()));
        o
    }

    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("part_id", Json::Str(self.part_id.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("spec", Json::Str(self.spec.clone()));
        o.set("qty", Json::Str(self.qty.clone()));
        o.set("unit", Json::Str(if self.unit.is_empty() { "件".into() } else { self.unit.clone() }));
        o.set("supplier", Json::Str(self.supplier.clone()));
        o.set("sku", Json::Str(self.sku.clone()));
        o.set("url", Json::Str(self.url.clone()));
        o.set("unit_price", Json::Str(self.unit_price.clone()));
        o.set("currency", Json::Str(if self.currency.is_empty() { "CNY".into() } else { self.currency.clone() }));
        o.set("moq", Json::Str(self.moq.clone()));
        o.set("lead_time_days", Json::Str(self.lead_time_days.clone()));
        o.set("shipping_cny", Json::Str(self.shipping_cny.clone()));
        o.set("price_source", Json::Str(self.price_source.clone()));
        o.set("quote_status", Json::Str(if self.quote_status.is_empty() { "unquoted".into() } else { self.quote_status.clone() }));
        o.set("price_updated_at", Json::Str(self.price_updated_at.clone()));
        o.set("notes", Json::Str(self.notes.clone()));
        o.set("has_price", Json::Bool(csv::parse_num(&self.unit_price).is_some()));
        o
    }
}

fn finalize_row(mut row: BomRow, legacy: bool) -> BomRow {
    if row.unit.is_empty() {
        row.unit = "件".into();
    }
    if legacy {
        if row.currency.is_empty() && !row.unit_price.is_empty() {
            row.currency = "CNY".into();
        }
        if row.quote_status.is_empty() {
            row.quote_status = if row.unit_price.is_empty() {
                "unquoted".into()
            } else if row.notes.contains("参考价") || row.notes.contains("未询价") {
                "estimated".into()
            } else {
                "unquoted".into()
            };
        }
        if row.price_source.is_empty() && !row.unit_price.is_empty() {
            row.price_source = "manual".into();
        }
    }
    if row.price_source.is_empty() && row.quote_status.is_empty() {
        row.quote_status = "unquoted".into();
    }
    if row.quote_status.is_empty() {
        row.quote_status = "unquoted".into();
    }
    row
}

/// 校验并解析项目内相对路径（允许尚不存在的目标，但禁止绝对路径/`..` 越界）。
pub fn safe_rel(root: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err(err("usage", "缺少 BOM 路径"));
    }
    let raw = Path::new(rel);
    if raw.is_absolute() {
        return Err(err("path", "路径必须是相对项目根的路径"));
    }
    for c in raw.components() {
        if matches!(c, std::path::Component::ParentDir) {
            return Err(err("path", "拒绝访问项目根之外的路径"));
        }
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| err("path", format!("项目根不可访问: {}", e)))?;
    Ok(root_canon.join(raw))
}

/// 读 BOM：返回 (行, 是否旧中文格式)；旧格式不直接报错，按别名映射读入。
pub fn load(root: &Path, rel: &str) -> Result<(Vec<BomRow>, bool), ToolError> {
    let p = safe_rel(root, rel)?;
    if !p.is_file() {
        return Err(err(
            "not_found",
            format!("找不到 BOM 文件：{}（可在采购面板从已有 BOM.csv 选择，或先导入报价 CSV）", rel),
        ));
    }
    let text = fs::read_to_string(&p).map_err(|e| err("io", format!("读 BOM 失败: {}", e)))?;
    let table = csv::parse(&text);
    if table.len() < 1 {
        return Err(err("bom_invalid", "BOM 文件是空的"));
    }
    let headers = &table[0];
    let mapping: Vec<Option<&'static str>> = headers.iter().map(|h| canonical_of_header(h)).collect();
    if mapping.iter().all(|m| m.is_none()) {
        return Err(err(
            "bom_invalid",
            format!(
                "BOM 表头无法识别（需要 part_id/name/spec/qty/unit_price 等列，或 件号/名称/规格/数量/参考单价(CNY)）"
            ),
        ));
    }
    let legacy = !headers.iter().any(|h| h.trim().eq_ignore_ascii_case("quote_status"));
    let mut rows = Vec::new();
    for data in table.iter().skip(1) {
        let mut row = BomRow::default();
        let mut touched = false;
        for (i, cell) in data.iter().enumerate() {
            if let Some(Some(key)) = mapping.get(i) {
                row.set_field(key, cell);
                touched = true;
            }
        }
        if !touched {
            continue;
        }
        if row.part_id.is_empty() && row.name.is_empty() && row.sku.is_empty() {
            continue;
        }
        if row.part_id.is_empty() {
            // 旧表可能只有料号/名称：用 sku 或 name 兜底成 part_id，避免回写丢行
            row.part_id = if !row.sku.is_empty() { row.sku.clone() } else { row.name.clone() };
        }
        rows.push(finalize_row(row, legacy));
    }
    Ok((rows, legacy))
}

/// 写回标准 `bom.line@1` CSV（覆盖前备份到 runs/agent/backup）。
pub fn save(root: &Path, rel: &str, rows: &[BomRow]) -> Result<PathBuf, ToolError> {
    let p = safe_rel(root, rel)?;
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| err("io", format!("建 BOM 目录失败: {}", e)))?;
    }
    if p.is_file() {
        let _ = crate::fsutil::backup_file(root, &p, "pricing");
    }
    let headers: Vec<String> = COLS.iter().map(|c| c.to_string()).collect();
    let body: Vec<Vec<String>> = rows.iter().map(|r| r.to_fields()).collect();
    let text = csv::write_table(&headers, &body);
    let tmp = p.with_extension("csv.tmp");
    fs::write(&tmp, text.as_bytes()).map_err(|e| err("io", format!("写 BOM 失败: {}", e)))?;
    fs::rename(&tmp, &p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        err("io", format!("替换 BOM 文件失败: {}", e))
    })?;
    Ok(p)
}

fn rel_str(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|x| x.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.to_string_lossy().replace('\\', "/"))
}

/// 扫描可操作的 BOM 候选（资产 BOM、交付输出 BOM、采购自建 BOM）。
pub fn candidates(root: &Path) -> Vec<Json> {
    let mut out: Vec<(f64, Json)> = Vec::new();
    let mut push = |p: PathBuf, label: &str, asset: &str| {
        if !p.is_file() {
            return;
        }
        let text = fs::read_to_string(&p).unwrap_or_default();
        let rows = csv::parse(&text);
        let count = rows.len().saturating_sub(1);
        let mtime = fs::metadata(&p)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut o = Json::obj();
        o.set("path", Json::Str(rel_str(root, &p)));
        o.set("label", Json::Str(label.into()));
        o.set("asset", Json::Str(asset.into()));
        o.set("rows", Json::Num(count as f64));
        o.set("mtime", Json::Num(mtime));
        out.push((mtime, o));
    };
    if let Ok(rd) = fs::read_dir(root.join("deliverables")) {
        for ent in rd.flatten() {
            let dir = ent.path();
            if dir.is_dir() {
                let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                push(dir.join("BOM.csv"), "资产 BOM", &name);
            }
        }
    }
    if let Ok(rd) = fs::read_dir(root.join("output")) {
        for ent in rd.flatten() {
            let dir = ent.path();
            if dir.is_dir() {
                let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                push(dir.join("docs").join("BOM.csv"), "交付输出 BOM", &name);
            }
        }
    }
    if let Ok(rd) = fs::read_dir(root.join(".yuheng").join("pricing").join("boms")) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()).map(|e| e.eq_ignore_ascii_case("csv")).unwrap_or(false) {
                push(p, "采购自建 BOM", "");
            }
        }
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out.into_iter().take(30).map(|(_, v)| v).collect()
}

pub fn history_path(root: &Path) -> PathBuf {
    root.join(".yuheng").join("pricing").join("history.jsonl")
}

/// 追加一条价格更新历史（可追溯：旧值/新值/来源/时间）。
pub fn history_append(root: &Path, record: &Json) -> Result<PathBuf, ToolError> {
    use std::io::Write;
    let p = history_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建采购目录失败: {}", e)))?;
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .map_err(|e| err("io", format!("写价格历史失败: {}", e)))?;
    writeln!(f, "{}", record.to_compact()).map_err(|e| err("io", format!("写价格历史失败: {}", e)))?;
    Ok(p)
}

pub fn read_history(root: &Path, limit: usize) -> Json {
    let p = history_path(root);
    let mut rows: Vec<Json> = fs::read_to_string(&p)
        .map(|t| {
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| json::parse(l).ok())
                .collect()
        })
        .unwrap_or_default();
    let total = rows.len();
    if rows.len() > limit {
        rows = rows.split_off(rows.len() - limit);
    }
    rows.reverse();
    let mut out = Json::obj();
    out.set("path", Json::Str(rel_str(root, &p)));
    out.set("total", Json::Num(total as f64));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("entries", Json::Arr(rows));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_header_maps_and_defaults() {
        let h = vec!["件号", "名称", "规格", "数量", "参考单价(CNY)", "来源/工艺", "价格说明"];
        let mapped: Vec<_> = h.iter().map(|x| canonical_of_header(x)).collect();
        assert_eq!(mapped[0], Some("part_id"));
        assert_eq!(mapped[4], Some("unit_price"));
        assert_eq!(canonical_of_header("参考小计(CNY)"), None);
        let mut r = BomRow::default();
        r.set_field("part_id", "U1");
        r.set_field("unit_price", "78.00");
        r.set_field("notes", "参考价（未询价）");
        let r = finalize_row(r, true);
        assert_eq!(r.quote_status, "estimated");
        assert_eq!(r.price_source, "manual");
        assert_eq!(r.currency, "CNY");
    }

    #[test]
    fn clean_price_drops_pending() {
        assert_eq!(clean_price("待补"), "");
        assert_eq!(clean_price("—"), "");
        assert_eq!(clean_price("¥1,234.50"), "1234.50");
    }
}
