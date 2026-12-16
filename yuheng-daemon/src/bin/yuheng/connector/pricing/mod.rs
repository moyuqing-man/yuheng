//! 采购平台连接器（`pricing.provider@1`）：只读价格 / MOQ / 交期，授权复用连接器框架与 DPAPI。
//!
//! 合规边界：不写爬虫、不做自动下单/支付；只在用户点「刷新价格」时按型号/关键词发起查询；
//! 批量前确认；缓存默认 24h；所有查询与导入写审计。
//!
//! 文件：`pricing/bom.rs`（BOM 读写与历史）、本文件（provider 适配、缓存、刷新、报价导入、RFQ）。

pub mod bom;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::ToolError;
use crate::json::{self, Json};

use super::{csv, http, registry, secrets, state};
use bom::BomRow;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

const QUERY_PER_MIN: usize = 20;
const QUERY_PER_DAY: usize = 500;

fn s(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

fn truthy(v: &Json, key: &str) -> bool {
    match v.get(key) {
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0,
        Some(Json::Str(x)) => matches!(x.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        _ => false,
    }
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect::<String>() + "…"
    }
}

fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|x| x.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.to_string_lossy().replace('\\', "/"))
}

fn pricing_dir(root: &Path, sub: &str) -> PathBuf {
    root.join(".yuheng").join("pricing").join(sub)
}

/* ------------------------------ 价目源查询 ------------------------------ */

fn pick_str(v: &Json, keys: &[&str]) -> String {
    for k in keys {
        if let Some(x) = v.get(k) {
            match x {
                Json::Str(s) => {
                    if !s.trim().is_empty() {
                        return s.trim().to_string();
                    }
                }
                Json::Num(n) => return csv::num_str(*n),
                _ => {}
            }
        }
    }
    String::new()
}

fn pick_num(v: &Json, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(x) = v.get(k) {
            if let Some(n) = x.as_f64() {
                return Some(n);
            }
            if let Some(st) = x.as_str() {
                if let Some(n) = csv::parse_num(st) {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn normalize_offer(v: &Json) -> Option<Json> {
    if !matches!(v, Json::Obj(_)) {
        return None;
    }
    let mpn = pick_str(v, &["mpn", "sku", "model", "part_id", "partId", "code", "料号", "型号"]);
    let name = pick_str(v, &["name", "title", "subject", "desc", "description", "名称"]);
    if mpn.is_empty() && name.is_empty() {
        return None;
    }
    let price = pick_num(v, &["price", "unit_price", "unitPrice", "price_cny", "cny", "单价"]);
    let mut o = Json::obj();
    o.set("mpn", Json::Str(if mpn.is_empty() { name.clone() } else { mpn }));
    o.set("name", Json::Str(name));
    if let Some(p) = price {
        o.set("price", Json::Num(p));
    }
    let cur = pick_str(v, &["currency", "币种"]);
    o.set("currency", Json::Str(if cur.is_empty() { "CNY".into() } else { cur }));
    if let Some(n) = pick_num(v, &["moq", "min_order", "起订量"]) {
        o.set("moq", Json::Num(n));
    }
    if let Some(n) = pick_num(v, &["lead_time_days", "lead_time", "leadTimeDays", "leadtime", "delivery_days", "交期"]) {
        o.set("lead_time_days", Json::Num(n));
    }
    let url = pick_str(v, &["url", "link", "href", "链接"]);
    if !url.is_empty() {
        o.set("url", Json::Str(url));
    }
    let supplier = pick_str(v, &["supplier", "vendor", "shop", "供应商"]);
    if !supplier.is_empty() {
        o.set("supplier", Json::Str(supplier));
    }
    let sku = pick_str(v, &["sku", "sku_id", "item_id"]);
    if !sku.is_empty() {
        o.set("sku", Json::Str(sku));
    }
    Some(o)
}

/// 从多种常见外壳里抽出 items 并归一化；完全没有 items 字段时返回 None（契约不符）。
fn extract_offers(v: &Json) -> Option<Vec<Json>> {
    let list: Option<Vec<Json>> = if let Some(a) = v.as_arr() {
        Some(a.clone())
    } else {
        v.get("items")
            .and_then(|x| x.as_arr())
            .cloned()
            .or_else(|| v.get("offers").and_then(|x| x.as_arr()).cloned())
            .or_else(|| v.get("data").and_then(|d| d.get("items")).and_then(|x| x.as_arr()).cloned())
            .or_else(|| v.get("data").and_then(|d| d.as_arr()).cloned())
            .or_else(|| v.get("result").and_then(|d| d.get("items")).and_then(|x| x.as_arr()).cloned())
    };
    list.map(|l| l.iter().filter_map(normalize_offer).collect())
}

fn query_http(keyword: &str, config: &Json, fields: &BTreeMap<String, String>, mode: &str) -> Result<Vec<Json>, ToolError> {
    let endpoint = config.get("endpoint").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if endpoint.is_empty() {
        return Err(err(
            "provider_config",
            "缺少只读查询接口地址（endpoint）：请在授权详情里填写开放平台的商品搜索接口地址（可指向自建适配网关）",
        ));
    }
    let mut body = Json::obj();
    body.set("q", Json::Str(keyword.to_string()));
    body.set(
        "capabilities",
        Json::Arr(vec![
            Json::Str("search".into()),
            Json::Str("price".into()),
            Json::Str("moq".into()),
            Json::Str("lead_time".into()),
        ]),
    );
    body.set("limit", Json::Num(5.0));
    let body_text = body.to_compact();
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json; charset=utf-8".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), "yuheng-pricing/1".to_string()),
    ];
    match mode {
        "api_key" => {
            if let Some(k) = fields.get("api_key").filter(|x| !x.is_empty()) {
                headers.push(("Authorization".to_string(), format!("Bearer {}", k)));
            }
        }
        "app_credentials" => {
            let app_key = config.get("app_key").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let app_secret = fields.get("app_secret").cloned().unwrap_or_default();
            if app_key.is_empty() || app_secret.is_empty() {
                return Err(err("provider_config", "缺少 AppKey 或 AppSecret"));
            }
            let ts = format!("{}", crate::team::now_ts() as i64);
            let sig = super::secrets::hex_encode(&crate::team::channel::hmac_sha256(
                app_secret.as_bytes(),
                format!("{}.{}", ts, body_text).as_bytes(),
            ));
            headers.push(("X-App-Key".to_string(), app_key));
            headers.push(("X-Timestamp".to_string(), ts));
            headers.push(("X-Signature".to_string(), sig));
        }
        _ => {}
    }
    let resp = http::request("POST", &endpoint, &headers, Some(&body_text), 12)?;
    if resp.status == 401 || resp.status == 403 {
        return Err(err(
            "pricing_unauthorized",
            format!(
                "平台凭证无效或未通过资质审核（HTTP {}）：请检查 API Key / AppKey+AppSecret，并确认已获得只读商品接口权限",
                resp.status
            ),
        ));
    }
    if resp.status == 429 {
        return Err(err("pricing_rate_limited", "平台限流（HTTP 429），请稍后重试"));
    }
    if resp.status < 200 || resp.status >= 300 {
        return Err(err(
            "pricing_error",
            format!("价目源返回 HTTP {}：{}", resp.status, truncate(resp.body.trim(), 160)),
        ));
    }
    let v = json::parse(resp.body.trim()).map_err(|e| {
        err(
            "pricing_bad_response",
            format!("价目源返回不是 JSON（{}）：{}", e, truncate(resp.body.trim(), 120)),
        )
    })?;
    extract_offers(&v).ok_or_else(|| {
        err(
            "pricing_bad_response",
            "返回内容不符合 pricing.provider@1（缺少 items 数组；需要 {items:[{mpn,name,price,currency,moq,lead_time_days,url,supplier,sku}]}）",
        )
    })
}

fn header_idx(headers: &[String], names: &[&str]) -> Option<usize> {
    for (i, h) in headers.iter().enumerate() {
        let n: String = h.trim().to_lowercase().replace(' ', "").replace('_', "");
        for want in names {
            if n == want.replace(' ', "").replace('_', "") {
                return Some(i);
            }
        }
    }
    None
}

fn query_csv(root: &Path, keyword: &str, config: &Json) -> Result<Vec<Json>, ToolError> {
    let rel = config
        .get("csv_path")
        .and_then(|x| x.as_str())
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| ".yuheng/pricing/pricebook.csv".to_string());
    let p = bom::safe_rel(root, &rel)?;
    if !p.is_file() {
        return Err(err(
            "pricebook_missing",
            format!("找不到 CSV 价目表：{}（请放到该路径，或在授权里改 csv_path）", rel),
        ));
    }
    let text = fs::read_to_string(&p).map_err(|e| err("io", format!("读 CSV 价目表失败: {}", e)))?;
    let table = csv::parse(&text);
    if table.len() < 2 {
        return Ok(vec![]);
    }
    let headers = &table[0];
    let c_mpn = header_idx(headers, &["mpn", "料号", "型号", "sku"]);
    let c_name = header_idx(headers, &["name", "名称", "品名"]);
    let c_price = header_idx(headers, &["price", "unit_price", "单价"]).ok_or_else(|| {
        err("csv_invalid", "CSV 价目表缺少 price/单价 列（需要 mpn,name,price,currency,moq,lead_time_days,url,supplier,sku）")
    })?;
    let c_cur = header_idx(headers, &["currency", "币种"]);
    let c_moq = header_idx(headers, &["moq", "起订量"]);
    let c_lead = header_idx(headers, &["lead_time_days", "lead_time", "交期"]);
    let c_url = header_idx(headers, &["url", "链接"]);
    let c_sup = header_idx(headers, &["supplier", "供应商"]);
    let c_sku = header_idx(headers, &["sku"]);
    let q = keyword.trim().to_lowercase();
    let mut out = Vec::new();
    for row in table.iter().skip(1) {
        let get = |idx: Option<usize>| -> String {
            idx.and_then(|i| row.get(i)).map(|x| x.trim().to_string()).unwrap_or_default()
        };
        let mpn = get(c_mpn);
        let name = get(c_name);
        let sku = get(c_sku);
        if !q.is_empty() {
            let hay = format!("{} {} {}", mpn, name, sku).to_lowercase();
            if !hay.contains(&q) {
                continue;
            }
        }
        let price = match csv::parse_num(&get(Some(c_price))) {
            Some(n) => n,
            None => continue,
        };
        let mut o = Json::obj();
        o.set("mpn", Json::Str(if mpn.is_empty() { name.clone() } else { mpn }));
        o.set("name", Json::Str(name));
        o.set("price", Json::Num(price));
        let cur = get(c_cur);
        o.set("currency", Json::Str(if cur.is_empty() { "CNY".into() } else { cur }));
        if let Some(n) = csv::parse_num(&get(c_moq)) {
            o.set("moq", Json::Num(n));
        }
        if let Some(n) = csv::parse_num(&get(c_lead)) {
            o.set("lead_time_days", Json::Num(n));
        }
        let url = get(c_url);
        if !url.is_empty() {
            o.set("url", Json::Str(url));
        }
        let sup = get(c_sup);
        if !sup.is_empty() {
            o.set("supplier", Json::Str(sup));
        }
        if !sku.is_empty() {
            o.set("sku", Json::Str(sku));
        }
        out.push(o);
        if out.len() >= 5 {
            break;
        }
    }
    Ok(out)
}

/// 调某个采购平台查一条关键词（只读）。
pub fn query_provider(root: &Path, id: &str, keyword: &str) -> Result<Vec<Json>, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("unknown_provider", format!("未知采购平台：{}", id)))?;
    if def.group != "pricing" {
        return Err(err("unknown_provider", format!("{} 不是采购数据源连接器", id)));
    }
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Err(err("usage", "缺少查询关键词（型号 / 料号）"));
    }
    let entry = state::get(root, id);
    let config = entry.get("config").cloned().unwrap_or_else(Json::obj);
    let fields = secrets::get_fields(id);
    let mode = entry
        .get("mode")
        .and_then(|x| x.as_str())
        .filter(|x| !x.is_empty())
        .unwrap_or(def.default_mode)
        .to_string();
    if id == "pricing.csv" {
        query_csv(root, keyword, &config)
    } else {
        query_http(keyword, &config, &fields, registry::auth_mode_of(def, &mode))
    }
}

/* ------------------------------ 缓存 ------------------------------ */

fn cache_path(root: &Path) -> PathBuf {
    pricing_dir(root, "cache.json")
}

fn cache_load(root: &Path) -> Vec<(String, Json)> {
    fs::read_to_string(cache_path(root))
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.as_obj().cloned())
        .unwrap_or_default()
}

fn cache_save(root: &Path, entries: &[(String, Json)]) -> Result<(), ToolError> {
    let p = cache_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建缓存目录失败: {}", e)))?;
    }
    let mut obj = Json::obj();
    for (k, v) in entries {
        obj.set(k, v.clone());
    }
    let _ = fs::write(&p, obj.to_compact());
    Ok(())
}

fn cache_key(id: &str, keyword: &str) -> String {
    format!("{}|{}", id, keyword.trim().to_lowercase())
}

/// 命中且未超过 TTL（小时）才返回缓存；返回值带上缓存时间戳。
fn cache_get(root: &Path, id: &str, keyword: &str, ttl_hours: f64, now: f64) -> Option<(Vec<Json>, f64)> {
    let key = cache_key(id, keyword);
    let entries = cache_load(root);
    let (_, v) = entries.into_iter().find(|(k, _)| k == &key)?;
    let at = v.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let ttl = ttl_hours.max(0.0);
    if ttl <= 0.0 || now - at > ttl * 3600.0 {
        return None;
    }
    let offers = v.get("offers").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    Some((offers, at))
}

fn cache_put(root: &Path, id: &str, keyword: &str, offers: &[Json], now: f64) {
    let mut entries = cache_load(root);
    // 清理 7 天前的条目
    entries.retain(|(_, v)| now - v.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= 7.0 * 86400.0);
    let key = cache_key(id, keyword);
    let mut v = Json::obj();
    v.set("at", Json::Num(now));
    v.set("offers", Json::Arr(offers.to_vec()));
    entries.retain(|(k, _)| k != &key);
    entries.push((key, v));
    let _ = cache_save(root, &entries);
}

pub fn cache_stats(root: &Path, id: &str) -> Json {
    let entries = cache_load(root);
    let prefix = format!("{}|", id);
    let mut count = 0;
    for (k, _) in &entries {
        if k.starts_with(&prefix) {
            count += 1;
        }
    }
    let mut o = Json::obj();
    o.set("entries", Json::Num(count as f64));
    o
}

/* ------------------------------ 测试查询 ------------------------------ */

/// 授权向导第 4 步：查一个件（默认关键词 test / payload.q），不走缓存。
pub fn test_provider(root: &Path, id: &str, payload: &Json) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("unknown_provider", id.to_string()))?;
    if def.group != "pricing" {
        return Err(err("unknown_provider", id.to_string()));
    }
    let keyword = {
        let q = s(payload, "q");
        if q.is_empty() { s(payload, "keyword") } else { q }
    };
    let keyword = if keyword.is_empty() { "test".to_string() } else { keyword };
    let now = crate::team::now_ts();
    match query_provider(root, id, &keyword) {
        Ok(offers) => {
            crate::audit::log(
                root,
                "pricing.query",
                &[
                    ("provider", Json::Str(id.to_string())),
                    ("q", Json::Str(keyword.clone())),
                    ("cache_hit", Json::Bool(false)),
                    ("ok", Json::Bool(true)),
                    ("count", Json::Num(offers.len() as f64)),
                    ("purpose", Json::Str("test".into())),
                ],
            );
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("provider", Json::Str(id.to_string()));
            out.set("q", Json::Str(keyword));
            out.set("count", Json::Num(offers.len() as f64));
            out.set("offers", Json::Arr(offers.into_iter().take(3).collect()));
            out.set("tested_at", Json::Str(crate::team::iso_local(now)));
            out.set("note", Json::Str(if out.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) > 0.0 {
                "查询成功（只读价格/MOQ/交期；不会下单或支付）".into()
            } else {
                "接口连通，但没查到这个关键词的报价；可换一个真实型号再测".into()
            }));
            Ok(out)
        }
        Err(e) => {
            crate::audit::log(
                root,
                "pricing.query",
                &[
                    ("provider", Json::Str(id.to_string())),
                    ("q", Json::Str(keyword)),
                    ("cache_hit", Json::Bool(false)),
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str(e.code.to_string())),
                    ("purpose", Json::Str("test".into())),
                ],
            );
            Err(e)
        }
    }
}

/* ------------------------------ 刷新价格 ------------------------------ */

fn ttl_hours_of(entry: &Json, override_hours: Option<f64>) -> f64 {
    if let Some(h) = override_hours {
        return h.max(0.0);
    }
    entry
        .get("config")
        .and_then(|c| c.get("cache_ttl_hours"))
        .and_then(|x| x.as_f64())
        .or_else(|| entry.get("cache_ttl_hours").and_then(|x| x.as_f64()))
        .unwrap_or(24.0)
        .clamp(0.0, 168.0)
}

fn connected_pricing_ids(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for def in registry::all().iter().filter(|d| d.group == "pricing") {
        let e = state::get(root, def.id);
        if state::state_of(&e) == "connected" {
            out.push(def.id.to_string());
        }
    }
    out
}

fn changed_fields(old: &Json, new: &Json) -> Vec<String> {
    let mut out = Vec::new();
    for k in [
        "unit_price", "currency", "quote_status", "price_source", "price_updated_at", "supplier", "moq",
        "lead_time_days", "sku", "url",
    ] {
        let a = old.get(k).and_then(|x| x.as_str()).unwrap_or("");
        let b = new.get(k).and_then(|x| x.as_str()).unwrap_or("");
        if a != b {
            out.push(k.to_string());
        }
    }
    out
}

fn offer_matches_row(offer: &Json, row: &BomRow) -> bool {
    let want = row.sku.trim().to_lowercase();
    if want.is_empty() {
        return false;
    }
    let mpn = offer.get("mpn").and_then(|x| x.as_str()).unwrap_or("").trim().to_lowercase();
    let sku = offer.get("sku").and_then(|x| x.as_str()).unwrap_or("").trim().to_lowercase();
    mpn == want || (!sku.is_empty() && sku == want)
}

fn apply_offer(row: &mut BomRow, offer: &Json, ttl_note: &str) {
    let _ = ttl_note;
    if let Some(p) = offer.get("price").and_then(|x| x.as_f64()) {
        row.unit_price = csv::num_str(p);
    }
    if let Some(c) = offer.get("currency").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
        row.currency = c.trim().to_string();
    } else if row.currency.is_empty() {
        row.currency = "CNY".into();
    }
    if let Some(m) = offer.get("moq").and_then(|x| x.as_f64()) {
        row.moq = csv::num_str(m);
    }
    if let Some(l) = offer.get("lead_time_days").and_then(|x| x.as_f64()) {
        row.lead_time_days = csv::num_str(l);
    }
    if let Some(u) = offer.get("url").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
        row.url = u.trim().to_string();
    }
    if let Some(sup) = offer.get("supplier").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
        row.supplier = sup.trim().to_string();
    }
    if row.sku.trim().is_empty() {
        if let Some(m) = offer.get("mpn").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
            row.sku = m.trim().to_string();
        } else if let Some(sk) = offer.get("sku").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
            row.sku = sk.trim().to_string();
        }
    }
    row.price_source = "platform_api".into();
    row.quote_status = "listed".into();
    row.price_updated_at = crate::team::iso_local(crate::team::now_ts());
    if row.unit.is_empty() {
        row.unit = "件".into();
    }
}

/// 刷新价格：批量匹配型号 → 调已授权 provider → 写回 `listed + source + time` → 差异报告。
pub fn refresh(root: &Path, payload: &Json) -> Result<Json, ToolError> {
    let bom_rel = s(payload, "bom");
    if bom_rel.is_empty() {
        return Err(err("usage", "缺少 bom（BOM 文件相对路径）"));
    }
    let (mut rows, legacy) = bom::load(root, &bom_rel)?;
    let now = crate::team::now_ts();

    // 选择 provider：payload.providers 数组 / provider 字符串 / 默认全部已连接
    let mut providers: Vec<String> = Vec::new();
    if let Some(arr) = payload.get("providers").and_then(|x| x.as_arr()) {
        for x in arr {
            if let Some(id) = x.as_str() {
                if !id.trim().is_empty() && !providers.iter().any(|p| p == id.trim()) {
                    providers.push(id.trim().to_string());
                }
            }
        }
    }
    if let Some(p) = payload.get("provider").and_then(|x| x.as_str()) {
        if !p.trim().is_empty() && !providers.iter().any(|x| x == p.trim()) {
            providers.push(p.trim().to_string());
        }
    }
    if providers.is_empty() {
        providers = connected_pricing_ids(root);
    }
    if providers.is_empty() {
        return Err(err(
            "no_provider",
            "还没有已授权的采购数据源：请先到「采购授权」连接 CSV 价目表、通用 HTTP 或开放平台（未授权平台会显示申请指引）",
        ));
    }
    for id in &providers {
        let def = registry::find(id).ok_or_else(|| err("unknown_provider", format!("未知采购平台：{}", id)))?;
        if def.group != "pricing" {
            return Err(err("unknown_provider", format!("{} 不是采购数据源", id)));
        }
        let e = state::get(root, id);
        let st = state::state_of(&e);
        if st == "revoked" || st == "unconfigured" {
            return Err(err(
                "not_authorized",
                format!("{} 尚未授权或已断开（当前状态：{}），请先连接并测试", def.name, state::state_label(&st)),
            ));
        }
    }

    // 过滤行
    let part_filter: Vec<String> = payload
        .get("part_ids")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let mut plan: Vec<(usize, String)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if !part_filter.is_empty() && !part_filter.iter().any(|p| p == &r.part_id) {
            continue;
        }
        let mut kw = String::new();
        if let Some(map) = payload.get("keywords") {
            kw = map.get(&r.part_id).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        }
        if kw.is_empty() {
            kw = r.sku.trim().to_string();
        }
        if kw.is_empty() {
            kw = r.part_id.trim().to_string();
        }
        if kw.is_empty() {
            kw = r.name.trim().to_string();
        }
        if !kw.is_empty() {
            plan.push((i, kw));
        }
    }
    if plan.is_empty() {
        return Err(err("usage", "选中的 BOM 行没有可查询的型号/关键词（请补 sku 或 part_id）"));
    }

    // 批量前确认（>1 条且未带 confirm=true 时，不发送任何请求）
    let confirmed = truthy(payload, "confirm");
    if plan.len() > 1 && !confirmed {
        let preview: Vec<Json> = plan
            .iter()
            .map(|(i, kw)| {
                let mut o = Json::obj();
                o.set("part_id", Json::Str(rows[*i].part_id.clone()));
                o.set("name", Json::Str(rows[*i].name.clone()));
                o.set("keyword", Json::Str(kw.clone()));
                o
            })
            .collect();
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("need_confirm", Json::Bool(true));
        out.set("count", Json::Num(plan.len() as f64));
        out.set(
            "providers",
            Json::Arr(providers.iter().map(|p| Json::Str(p.clone())).collect()),
        );
        out.set("preview", Json::Arr(preview));
        out.set(
            "message",
            Json::Str(format!(
                "将向 {} 个已授权数据源发送 {} 条型号/关键词查询（仅只读价格/MOQ/交期；CSV 源不发网络请求）。确认后才会执行。",
                providers.len(),
                plan.len()
            )),
        );
        return Ok(out);
    }

    let ttl_override = payload.get("cache_ttl_hours").and_then(|x| x.as_f64());
    let mut diff = Vec::new();
    let mut updated = 0usize;
    let mut failed = 0usize;
    let mut touched = false;

    for (row_idx, keyword) in plan {
        let row = rows[row_idx].clone();
        let old_snap = row.snapshot();
        let mut chosen: Option<(String, Json, bool, f64)> = None;
        let mut attempts: Vec<Json> = Vec::new();
        let mut last_err = String::new();

        for pid in &providers {
            let entry = state::get(root, pid);
            let ttl = ttl_hours_of(&entry, ttl_override);
            // 1) 缓存命中 → 不发请求
            if let Some((offers, at)) = cache_get(root, pid, &keyword, ttl, now) {
                crate::audit::log(
                    root,
                    "pricing.query",
                    &[
                        ("provider", Json::Str(pid.clone())),
                        ("q", Json::Str(keyword.clone())),
                        ("cache_hit", Json::Bool(true)),
                        ("ok", Json::Bool(true)),
                        ("count", Json::Num(offers.len() as f64)),
                        ("purpose", Json::Str("refresh".into())),
                    ],
                );
                if let Some(offer) = offers.iter().find(|o| offer_matches_row(o, &row)).or_else(|| offers.first()) {
                    chosen = Some((pid.clone(), offer.clone(), true, at));
                    break;
                }
                let mut a = Json::obj();
                a.set("provider", Json::Str(pid.clone()));
                a.set("cached", Json::Bool(true));
                a.set("ok", Json::Bool(false));
                a.set("error", Json::Str("缓存无匹配报价".into()));
                attempts.push(a);
                continue;
            }
            // 2) 限流
            let mut e = state::get(root, pid);
            if !state::rate_allow(&mut e, "queries", QUERY_PER_MIN, 60.0, QUERY_PER_DAY, now) {
                let _ = state::put(root, pid, &e);
                crate::audit::log(
                    root,
                    "pricing.query",
                    &[
                        ("provider", Json::Str(pid.clone())),
                        ("q", Json::Str(keyword.clone())),
                        ("cache_hit", Json::Bool(false)),
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("rate_limited".into())),
                        ("purpose", Json::Str("refresh".into())),
                    ],
                );
                let mut a = Json::obj();
                a.set("provider", Json::Str(pid.clone()));
                a.set("cached", Json::Bool(false));
                a.set("ok", Json::Bool(false));
                a.set("error", Json::Str("触发本地限流（20 次/分钟，500 次/日），请稍后重试".into()));
                attempts.push(a);
                last_err = "rate_limited".into();
                continue;
            }
            let _ = state::put(root, pid, &e);
            // 3) 真正查询
            match query_provider(root, pid, &keyword) {
                Ok(offers) => {
                    crate::audit::log(
                        root,
                        "pricing.query",
                        &[
                            ("provider", Json::Str(pid.clone())),
                            ("q", Json::Str(keyword.clone())),
                            ("cache_hit", Json::Bool(false)),
                            ("ok", Json::Bool(true)),
                            ("count", Json::Num(offers.len() as f64)),
                            ("purpose", Json::Str("refresh".into())),
                        ],
                    );
                    cache_put(root, pid, &keyword, &offers, now);
                    if let Some(offer) = offers.iter().find(|o| offer_matches_row(o, &row)).or_else(|| offers.first()) {
                        chosen = Some((pid.clone(), offer.clone(), false, now));
                        break;
                    }
                    let mut a = Json::obj();
                    a.set("provider", Json::Str(pid.clone()));
                    a.set("cached", Json::Bool(false));
                    a.set("ok", Json::Bool(false));
                    a.set("error", Json::Str("平台无匹配报价".into()));
                    attempts.push(a);
                }
                Err(e) => {
                    crate::audit::log(
                        root,
                        "pricing.query",
                        &[
                            ("provider", Json::Str(pid.clone())),
                            ("q", Json::Str(keyword.clone())),
                            ("cache_hit", Json::Bool(false)),
                            ("ok", Json::Bool(false)),
                            ("error", Json::Str(e.code.to_string())),
                            ("purpose", Json::Str("refresh".into())),
                        ],
                    );
                    let mut a = Json::obj();
                    a.set("provider", Json::Str(pid.clone()));
                    a.set("cached", Json::Bool(false));
                    a.set("ok", Json::Bool(false));
                    a.set("error", Json::Str(e.message.clone()));
                    attempts.push(a);
                    last_err = e.code.to_string();
                }
            }
        }

        if let Some((pid, offer, cached, _at)) = chosen {
            let mut new_row = rows[row_idx].clone();
            apply_offer(&mut new_row, &offer, "");
            let new_snap = new_row.snapshot();
            let cf = changed_fields(&old_snap, &new_snap);
            if !cf.is_empty() {
                let mut changes = Json::obj();
                for f in &cf {
                    let mut c = Json::obj();
                    c.set("old", Json::Str(old_snap.get(f).and_then(|x| x.as_str()).unwrap_or("").to_string()));
                    c.set("new", Json::Str(new_snap.get(f).and_then(|x| x.as_str()).unwrap_or("").to_string()));
                    changes.set(f, c);
                }
                let mut hist = Json::obj();
                hist.set("at", Json::Str(crate::team::iso_local(now)));
                hist.set("kind", Json::Str("price_refresh".into()));
                hist.set("bom", Json::Str(bom_rel.clone()));
                hist.set("part_id", Json::Str(new_row.part_id.clone()));
                hist.set("provider", Json::Str(pid.clone()));
                hist.set("cached", Json::Bool(cached));
                hist.set("source", Json::Str("platform_api".into()));
                hist.set("changes", changes);
                let _ = bom::history_append(root, &hist);
                updated += 1;
            }
            rows[row_idx] = new_row.clone();
            touched = true;
            let mut item = Json::obj();
            item.set("part_id", Json::Str(new_row.part_id.clone()));
            item.set("name", Json::Str(new_row.name.clone()));
            item.set("keyword", Json::Str(keyword));
            item.set("provider", Json::Str(pid));
            item.set("cached", Json::Bool(cached));
            item.set("ok", Json::Bool(true));
            item.set("old", old_snap);
            item.set("new", new_snap);
            item.set(
                "changed_fields",
                Json::Arr(cf.into_iter().map(Json::Str).collect()),
            );
            item.set("offer", offer);
            diff.push(item);
        } else {
            failed += 1;
            let mut item = Json::obj();
            item.set("part_id", Json::Str(row.part_id.clone()));
            item.set("name", Json::Str(row.name.clone()));
            item.set("keyword", Json::Str(keyword));
            item.set("ok", Json::Bool(false));
            item.set(
                "error",
                Json::Str(if last_err.is_empty() { "no_offer".into() } else { last_err }),
            );
            item.set("attempts", Json::Arr(attempts));
            diff.push(item);
        }
    }

    if touched {
        bom::save(root, &bom_rel, &rows)?;
    }
    let report = {
        let mut r = Json::obj();
        r.set("v", Json::Num(1.0));
        r.set("bom", Json::Str(bom_rel.clone()));
        r.set("at", Json::Str(crate::team::iso_local(now)));
        r.set(
            "providers",
            Json::Arr(providers.iter().map(|p| Json::Str(p.clone())).collect()),
        );
        r.set("updated", Json::Num(updated as f64));
        r.set("failed", Json::Num(failed as f64));
        r.set("legacy_converted", Json::Bool(legacy && touched));
        r.set("diff", Json::Arr(diff.clone()));
        r
    };
    let report_dir = pricing_dir(root, "reports");
    let _ = fs::create_dir_all(&report_dir);
    let report_name = format!("refresh_{}.json", (now * 1000.0) as i64);
    let _ = fs::write(report_dir.join(&report_name), report.to_pretty());
    let report_rel = rel_of(root, &report_dir.join(&report_name));
    crate::audit::log(
        root,
        "pricing.refresh",
        &[
            ("bom", Json::Str(bom_rel.clone())),
            ("updated", Json::Num(updated as f64)),
            ("failed", Json::Num(failed as f64)),
            ("report", Json::Str(report_rel.clone())),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("need_confirm", Json::Bool(false));
    out.set("bom", Json::Str(bom_rel));
    out.set("at", Json::Str(crate::team::iso_local(now)));
    out.set(
        "providers",
        Json::Arr(providers.iter().map(|p| Json::Str(p.clone())).collect()),
    );
    out.set("count", Json::Num(diff.len() as f64));
    out.set("updated", Json::Num(updated as f64));
    out.set("failed", Json::Num(failed as f64));
    out.set("report_path", Json::Str(report_rel));
    out.set("diff", Json::Arr(diff));
    out.set("legacy_converted", Json::Bool(legacy && touched));
    out.set(
        "disclaimer",
        Json::Str("平台标价（listed）仅供参考，未含运费/税/加工费；未授权平台价格不得作为报价依据。".into()),
    );
    Ok(out)
}

/* ------------------------------ 报价 CSV / XLSX 导入 ------------------------------ */

#[allow(dead_code)]
const IMPORT_KEYS: [&str; 11] = [
    "match",
    "mpn",
    "price",
    "moq",
    "lead_time_days",
    "supplier",
    "currency",
    "quote_date",
    "notes",
    "name",
    "url",
];

fn import_key(s: &str) -> Option<&'static str> {
    let k = s.trim().to_ascii_lowercase();
    match k.as_str() {
        "match" | "key" | "sku" | "part_id" | "ref" => Some("match"),
        "mpn" => Some("mpn"),
        "price" | "unit_price" => Some("price"),
        "moq" => Some("moq"),
        "lead_time_days" | "lead_time" => Some("lead_time_days"),
        "supplier" => Some("supplier"),
        "currency" => Some("currency"),
        "quote_date" | "date" => Some("quote_date"),
        "notes" | "remark" => Some("notes"),
        "name" => Some("name"),
        "url" => Some("url"),
        _ => None,
    }
}

fn norm_header(h: &str) -> String {
    h.trim()
        .trim_start_matches('\u{feff}')
        .to_lowercase()
        .replace(' ', "")
        .replace('_', "")
        .replace('-', "")
        .replace('（', "")
        .replace('）', "")
        .replace('(', "")
        .replace(')', "")
}

fn auto_col(headers: &[String], aliases: &[&str]) -> Option<usize> {
    let wants: Vec<String> = aliases.iter().map(|a| norm_header(a)).collect();
    headers.iter().position(|h| wants.iter().any(|w| *w == norm_header(h)))
}

fn xlsx_to_csv(path: &Path) -> Result<String, ToolError> {
    let script = r#"
import sys, csv, io
import openpyxl
wb = openpyxl.load_workbook(sys.argv[1], read_only=True, data_only=True)
ws = wb.active
out = io.StringIO()
w = csv.writer(out)
for row in ws.iter_rows(values_only=True):
    if any(c is not None and str(c).strip() != '' for c in row):
        w.writerow(['' if c is None else str(c) for c in row])
sys.stdout.write(out.getvalue())
"#;
    for py in ["python", "python3"] {
        match Command::new(py).arg("-c").arg(script).arg(path).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1").output() {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout).to_string();
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
            _ => continue,
        }
    }
    Err(err(
        "unsupported_format",
        "无法解析 XLSX（需要本机 Python + openpyxl）：请在 Excel/WPS 里另存为 UTF-8 CSV 后再导入",
    ))
}

fn read_quote_text(root: &Path, payload: &Json) -> Result<String, ToolError> {
    for k in ["csv_text", "content"] {
        if let Some(t) = payload.get(k).and_then(|x| x.as_str()) {
            if !t.trim().is_empty() {
                if t.starts_with("PK\u{0003}\u{0004}") {
                    return Err(err(
                        "unsupported_format",
                        "这是 XLSX/压缩二进制内容：请改用文件路径（支持自动转换），或在 Excel/WPS 另存为 UTF-8 CSV",
                    ));
                }
                return Ok(t.to_string());
            }
        }
    }
    let rel = {
        let a = s(payload, "csv");
        if a.is_empty() { s(payload, "csv_path") } else { a }
    };
    if rel.is_empty() {
        return Err(err("usage", "缺少报价文件：csv（相对路径）或 csv_text"));
    }
    let p = bom::safe_rel(root, &rel)?;
    if !p.is_file() {
        return Err(err("not_found", format!("找不到报价文件：{}", rel)));
    }
    let lower = rel.to_lowercase();
    if lower.ends_with(".xlsx") || lower.ends_with(".xls") {
        return xlsx_to_csv(&p);
    }
    if lower.ends_with(".xls") {
        return Err(err("unsupported_format", "不支持旧版 .xls，请另存为 .xlsx 或 CSV"));
    }
    fs::read_to_string(&p).map_err(|e| err("io", format!("读报价文件失败: {}", e)))
}

fn resolve_mapping(headers: &[String], mapping: Option<&Json>) -> (HashMap<String, usize>, Vec<String>) {
    let mut map: HashMap<String, usize> = HashMap::new();
    let mut warnings: Vec<String> = Vec::new();
    let find_col = |name: &str| -> Option<usize> {
        let want = norm_header(name);
        headers.iter().position(|h| norm_header(h) == want)
    };
    if let Some(Json::Obj(kv)) = mapping {
        for (k, v) in kv {
            let col_name = match v {
                Json::Str(x) => x.trim().to_string(),
                _ => continue,
            };
            let (target, col) = if let Some(tgt) = import_key(k) {
                (tgt, col_name)
            } else if let Some(tgt) = import_key(&col_name) {
                // 允许反向映射 {源表头: 标准字段}
                (tgt, k.trim().to_string())
            } else {
                warnings.push(format!("映射项 {} 不是可识别的字段，已忽略", k));
                continue;
            };
            match find_col(&col) {
                Some(idx) => {
                    map.insert(target.to_string(), idx);
                }
                None => warnings.push(format!("报价表里找不到列「{}」（映射到 {}）", col, target)),
            }
        }
    }
    // 自动补全（含没给 mapping 的情况）
    let fill = |map: &mut HashMap<String, usize>, key: &str, aliases: &[&str]| {
        if !map.contains_key(key) {
            if let Some(i) = auto_col(headers, aliases) {
                map.insert(key.to_string(), i);
            }
        }
    };
    fill(&mut map, "match", &["料号", "件号", "型号", "sku", "mpn", "ref", "part_id", "编号", "物料编码"]);
    fill(&mut map, "mpn", &["mpn", "料号", "型号"]);
    fill(&mut map, "price", &["unit_price", "price", "含税单价", "含税价", "报价", "单价", "价格"]);
    fill(&mut map, "moq", &["moq", "起订量", "最小起订量"]);
    fill(&mut map, "lead_time_days", &["lead_time_days", "lead_time", "交期", "货期"]);
    fill(&mut map, "supplier", &["supplier", "供应商", "厂商", "厂家"]);
    fill(&mut map, "currency", &["currency", "币种"]);
    fill(&mut map, "quote_date", &["quote_date", "date", "报价日期", "日期"]);
    fill(&mut map, "notes", &["notes", "remark", "备注", "说明"]);
    fill(&mut map, "name", &["name", "名称", "品名"]);
    fill(&mut map, "url", &["url", "链接"]);
    (map, warnings)
}

fn normalize_date(raw: &str, now_iso: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return now_iso.to_string();
    }
    if t.contains('T') {
        return t.to_string();
    }
    let parts: Vec<&str> = t.split(|c| c == '-' || c == '/' || c == '.').collect();
    if parts.len() == 3 {
        if let (Ok(y), Ok(m), Ok(d)) = (parts[0].trim().parse::<i32>(), parts[1].trim().parse::<u32>(), parts[2].trim().parse::<u32>()) {
            if y >= 1970 && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return format!("{:04}-{:02}-{:02}T00:00:00+08:00", y, m, d);
            }
        }
    }
    now_iso.to_string()
}

struct ImportPlan {
    bom_rel: String,
    mode: String,
    rows: Vec<BomRow>,
    legacy: bool,
    changes: Vec<Json>,
    unmatched: Vec<Json>,
    mapping_json: Json,
    warnings: Vec<String>,
    csv_rows: usize,
}

fn build_plan(root: &Path, payload: &Json) -> Result<ImportPlan, ToolError> {
    let bom_rel = s(payload, "bom");
    if bom_rel.is_empty() {
        return Err(err("usage", "缺少 bom（BOM 文件相对路径）"));
    }
    let mode = {
        let m = s(payload, "mode").to_ascii_lowercase();
        if m == "rfq" { "rfq".to_string() } else { "quote".to_string() }
    };
    let (rows, legacy) = bom::load(root, &bom_rel)?;
    let text = read_quote_text(root, payload)?;
    let table = csv::parse(&text);
    if table.len() < 2 {
        return Err(err("quote_empty", "报价文件里没有数据行（需要表头 + 至少一行报价）"));
    }
    let headers = table[0].clone();
    let mapping_val = payload.get("mapping");
    let (map, mut warnings) = resolve_mapping(&headers, mapping_val);
    if !map.contains_key("price") || (!map.contains_key("match") && !map.contains_key("mpn")) {
        return Err(err(
            "mapping_required",
            format!(
                "无法识别报价列：需要「价格」列和「料号/件号/型号」列。可用 mapping 指定，例如 {{\"match\":\"料号\",\"price\":\"单价\"}}。当前表头：{}",
                headers.join(" / ")
            ),
        ));
    }
    // mapping_json：标准字段 → 表头名
    let mut mapping_json = Json::obj();
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for k in keys {
        let idx = map[k];
        mapping_json.set(k, Json::Str(headers.get(idx).cloned().unwrap_or_default()));
    }

    let now = crate::team::now_ts();
    let now_iso = crate::team::iso_local(now);
    let mut new_rows = rows.clone();
    let mut changes: Vec<Json> = Vec::new();
    let mut unmatched: Vec<Json> = Vec::new();
    let data = &table[1..];

    for (ri, raw_row) in data.iter().enumerate() {
        let row_no = ri + 2; // 1-based，含表头
        let cell = |key: &str| -> String {
            map.get(key)
                .and_then(|i| raw_row.get(*i))
                .map(|x| x.trim().to_string())
                .unwrap_or_default()
        };
        let mut key_val = cell("match");
        if key_val.is_empty() {
            key_val = cell("mpn");
        }
        if key_val.is_empty() {
            key_val = cell("name");
        }
        if key_val.is_empty() {
            unmatched.push({
                let mut o = Json::obj();
                o.set("row", Json::Num(row_no as f64));
                o.set("reason", Json::Str("缺料号/件号匹配键".into()));
                o
            });
            continue;
        }
        let price_raw = cell("price");
        let price = match csv::parse_num(&price_raw) {
            Some(n) if n >= 0.0 => n,
            _ => {
                unmatched.push({
                    let mut o = Json::obj();
                    o.set("row", Json::Num(row_no as f64));
                    o.set("key", Json::Str(key_val));
                    o.set("reason", Json::Str(format!("价格不是有效数字: {}", if price_raw.is_empty() { "(空)".into() } else { price_raw })));
                    o
                });
                continue;
            }
        };
        let want = key_val.to_lowercase();
        let hit = new_rows.iter().position(|r| {
            r.sku.trim().to_lowercase() == want || r.part_id.trim().to_lowercase() == want
        });
        let idx = match hit {
            Some(i) => i,
            None => {
                unmatched.push({
                    let mut o = Json::obj();
                    o.set("row", Json::Num(row_no as f64));
                    o.set("key", Json::Str(key_val));
                    o.set("reason", Json::Str("BOM 中找不到对应料号/件号".into()));
                    o
                });
                continue;
            }
        };
        let old_row = new_rows[idx].clone();
        let old_snap = old_row.snapshot();
        let mut r = old_row.clone();
        r.unit_price = csv::num_str(price);
        let cur = cell("currency");
        if !cur.is_empty() {
            r.currency = cur;
        } else if r.currency.is_empty() {
            r.currency = "CNY".into();
        }
        let sup = cell("supplier");
        if !sup.is_empty() {
            r.supplier = sup;
        }
        let moq = cell("moq");
        if !moq.is_empty() {
            r.moq = csv::parse_num(&moq).map(csv::num_str).unwrap_or(moq);
        }
        let lead = cell("lead_time_days");
        if !lead.is_empty() {
            r.lead_time_days = csv::parse_num(&lead).map(csv::num_str).unwrap_or(lead);
        }
        let mpn = cell("mpn");
        if r.sku.trim().is_empty() && !mpn.is_empty() {
            r.sku = mpn.clone();
        }
        let url = cell("url");
        if !url.is_empty() {
            r.url = url;
        }
        if r.name.trim().is_empty() {
            let nm = cell("name");
            if !nm.is_empty() {
                r.name = nm;
            }
        }
        let qdate = normalize_date(&cell("quote_date"), &now_iso);
        let date_key = qdate.chars().take(10).collect::<String>();
        let qnotes = cell("notes");
        let origin = if mode == "rfq" { "RFQ 回填" } else { "报价 CSV 导入" };
        let mut note = format!("{} {}", origin, date_key);
        if !qnotes.is_empty() {
            note.push_str(&format!("：{}", qnotes));
        }
        r.notes = if r.notes.trim().is_empty() {
            note
        } else if r.notes.contains(origin) {
            r.notes.clone()
        } else {
            format!("{}；{}", r.notes.trim(), note)
        };
        r.price_source = if mode == "rfq" { "rfq".into() } else { "quote_csv".into() };
        r.quote_status = "quoted".into();
        r.price_updated_at = qdate;
        if r.unit.is_empty() {
            r.unit = "件".into();
        }
        let new_snap = r.snapshot();
        let cf = changed_fields(&old_snap, &new_snap);
        new_rows[idx] = r.clone();

        let mut ch = Json::obj();
        ch.set("part_id", Json::Str(r.part_id.clone()));
        ch.set("name", Json::Str(r.name.clone()));
        ch.set("match", Json::Str(key_val));
        ch.set("row", Json::Num(row_no as f64));
        ch.set("old", old_snap);
        ch.set("new", new_snap);
        ch.set("changed_fields", Json::Arr(cf.iter().map(|x| Json::Str(x.clone())).collect()));
        changes.push(ch);
        let _ = cf;
    }

    if changes.is_empty() && !unmatched.is_empty() {
        warnings.push("没有匹配到任何 BOM 行；请检查料号/件号列映射".into());
    }

    Ok(ImportPlan {
        bom_rel,
        mode,
        rows: new_rows,
        legacy,
        changes,
        unmatched,
        mapping_json,
        warnings,
        csv_rows: data.len(),
    })
}

fn plan_json(plan: &ImportPlan) -> Json {
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("bom", Json::Str(plan.bom_rel.clone()));
    out.set("mode", Json::Str(plan.mode.clone()));
    out.set("csv_rows", Json::Num(plan.csv_rows as f64));
    out.set("matched", Json::Num(plan.changes.len() as f64));
    out.set("legacy_bom", Json::Bool(plan.legacy));
    out.set("mapping", plan.mapping_json.clone());
    out.set("warnings", Json::Arr(plan.warnings.iter().map(|w| Json::Str(w.clone())).collect()));
    out.set("unmatched", Json::Arr(plan.unmatched.clone()));
    out.set("changes", Json::Arr(plan.changes.clone()));
    out
}

pub fn import_preview(root: &Path, payload: &Json) -> Result<Json, ToolError> {
    let plan = build_plan(root, payload)?;
    Ok(plan_json(&plan))
}

pub fn import_apply(root: &Path, payload: &Json) -> Result<Json, ToolError> {
    let plan = build_plan(root, payload)?;
    if plan.changes.is_empty() {
        let mut out = plan_json(&plan);
        out.set("updated", Json::Num(0.0));
        out.set("note", Json::Str("没有可回写的变更（BOM 未改动）".into()));
        return Ok(out);
    }
    bom::save(root, &plan.bom_rel, &plan.rows)?;
    let now = crate::team::now_ts();
    let kind = if plan.mode == "rfq" { "rfq_backfill" } else { "quote_import" };
    let source = if plan.mode == "rfq" { "rfq" } else { "quote_csv" };
    for ch in &plan.changes {
        let old = ch.get("old").cloned().unwrap_or_else(Json::obj);
        let new = ch.get("new").cloned().unwrap_or_else(Json::obj);
        let mut changes = Json::obj();
        for f in ch.get("changed_fields").and_then(|x| x.as_arr()).cloned().unwrap_or_default() {
            if let Some(fk) = f.as_str() {
                let mut c = Json::obj();
                c.set("old", Json::Str(old.get(fk).and_then(|x| x.as_str()).unwrap_or("").to_string()));
                c.set("new", Json::Str(new.get(fk).and_then(|x| x.as_str()).unwrap_or("").to_string()));
                changes.set(fk, c);
            }
        }
        let mut hist = Json::obj();
        hist.set("at", Json::Str(crate::team::iso_local(now)));
        hist.set("kind", Json::Str(kind.to_string()));
        hist.set("bom", Json::Str(plan.bom_rel.clone()));
        hist.set("part_id", Json::Str(ch.get("part_id").and_then(|x| x.as_str()).unwrap_or("").to_string()));
        hist.set("source", Json::Str(source.to_string()));
        hist.set("changes", changes);
        let _ = bom::history_append(root, &hist);
    }
    crate::audit::log(
        root,
        if plan.mode == "rfq" { "pricing.rfq_backfill" } else { "pricing.import" },
        &[
            ("bom", Json::Str(plan.bom_rel.clone())),
            ("mode", Json::Str(plan.mode.clone())),
            ("matched", Json::Num(plan.changes.len() as f64)),
            ("unmatched", Json::Num(plan.unmatched.len() as f64)),
        ],
    );
    let mut out = plan_json(&plan);
    out.set("updated", Json::Num(plan.changes.len() as f64));
    out.set("history_path", Json::Str(rel_of(root, &bom::history_path(root))));
    Ok(out)
}

pub fn rfq_backfill(root: &Path, payload: &Json) -> Result<Json, ToolError> {
    let mut p = payload.clone();
    p.set("mode", Json::Str("rfq".into()));
    import_apply(root, &p)
}

/* ------------------------------ RFQ 导出 ------------------------------ */

pub fn rfq_export(root: &Path, payload: &Json) -> Result<Json, ToolError> {
    let bom_rel = s(payload, "bom");
    if bom_rel.is_empty() {
        return Err(err("usage", "缺少 bom（BOM 文件相对路径）"));
    }
    let (rows, _legacy) = bom::load(root, &bom_rel)?;
    let include_all = truthy(payload, "all");
    let need_date = s(payload, "need_date");
    let material = s(payload, "material");
    let process = s(payload, "process");
    let global_target = s(payload, "target_price");

    let cols = [
        "ref", "mpn", "name", "spec", "material", "process", "qty", "target_price_cny", "need_date", "supplier", "notes",
    ];
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    for r in &rows {
        if !include_all && r.quote_status == "quoted" {
            continue;
        }
        let target = payload
            .get("targets")
            .and_then(|t| t.get(&r.part_id))
            .and_then(|x| match x {
                Json::Str(st) => Some(st.clone()),
                Json::Num(n) => Some(csv::num_str(*n)),
                _ => None,
            })
            .unwrap_or_else(|| global_target.clone());
        table_rows.push(vec![
            r.part_id.clone(),
            r.sku.clone(),
            r.name.clone(),
            r.spec.clone(),
            material.clone(),
            process.clone(),
            r.qty.clone(),
            target,
            need_date.clone(),
            r.supplier.clone(),
            r.notes.clone(),
        ]);
    }
    let headers: Vec<String> = cols.iter().map(|c| c.to_string()).collect();
    let csv_text = csv::write_table(&headers, &table_rows);
    let out_rel = {
        let custom = s(payload, "out_path");
        if !custom.is_empty() {
            custom
        } else {
            let stem = Path::new(&bom_rel)
                .file_stem()
                .and_then(|x| x.to_str())
                .unwrap_or("BOM");
            format!(".yuheng/pricing/rfq/RFQ_{}.csv", crate::team::safe_seg(stem))
        }
    };
    let out_path = bom::safe_rel(root, &out_rel)?;
    if let Some(d) = out_path.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建 RFQ 目录失败: {}", e)))?;
    }
    fs::write(&out_path, format!("\u{feff}{}", csv_text)).map_err(|e| err("io", format!("写 RFQ 失败: {}", e)))?;

    // 可选：经已连接的邮件连接器发送（纯文本 CSV 正文，避免附件复杂度）
    let mut emailed = false;
    let mut email_note = String::new();
    if truthy(payload, "send_email") {
        let entry = state::get(root, "email");
        let fields = secrets::get_fields("email");
        if state::state_of(&entry) == "connected" && fields.get("password").map(|x| !x.is_empty()).unwrap_or(false) {
            let cfg = entry.get("config").cloned().unwrap_or_else(Json::obj);
            let smtp = http::SmtpCfg {
                host: cfg.get("smtp_host").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                port: cfg.get("smtp_port").and_then(|x| x.as_str()).and_then(|x| x.parse().ok()).unwrap_or(0),
                security: cfg.get("security").and_then(|x| x.as_str()).unwrap_or("ssl").to_string(),
                username: cfg.get("username").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                password: fields.get("password").cloned().unwrap_or_default(),
                from: cfg.get("from_addr").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                to: cfg.get("to_addr").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            };
            let to_override = {
                let t = s(payload, "email_to");
                if t.is_empty() { None } else { Some(t) }
            };
            let subject = format!("RFQ 询价单 · {}（{} 项）", bom_rel, table_rows.len());
            let body = format!(
                "您好，\n\n以下是玉衡生成的询价清单（CSV 文本）。请按行填写 unit_price / moq / lead_time_days / supplier / quote_date 后回传 CSV，我们会在玉衡里回填。\n\n{}\n\n—— 玉衡 YUHENG（本邮件不含自动下单/支付承诺）",
                csv_text
            );
            match http::send_smtp(&smtp, &subject, &body, to_override.as_deref()) {
                Ok(()) => {
                    emailed = true;
                    email_note = "已通过邮件连接器发送".into();
                }
                Err(e) => {
                    email_note = format!("导出成功，但发信失败：{}", e.message);
                }
            }
        } else {
            email_note = "邮件连接器未连接，已仅导出 CSV".into();
        }
    }

    crate::audit::log(
        root,
        "pricing.rfq_export",
        &[
            ("bom", Json::Str(bom_rel.clone())),
            ("count", Json::Num(table_rows.len() as f64)),
            ("path", Json::Str(out_rel.clone())),
            ("emailed", Json::Bool(emailed)),
        ],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("bom", Json::Str(bom_rel));
    out.set("path", Json::Str(rel_of(root, &out_path)));
    out.set("count", Json::Num(table_rows.len() as f64));
    out.set(
        "columns",
        Json::Arr(cols.iter().map(|c| Json::Str(c.to_string())).collect()),
    );
    out.set("csv", Json::Str(csv_text));
    out.set("emailed", Json::Bool(emailed));
    out.set("email_note", Json::Str(email_note));
    out.set(
        "disclaimer",
        Json::Str("RFQ 清单为目标价/需求参考，不构成采购承诺；回填请用「RFQ 回填」导入。".into()),
    );
    Ok(out)
}

/* ------------------------------ 查询与视图 ------------------------------ */

pub fn audit_log(root: &Path, limit: usize) -> Json {
    let v = crate::audit::read(root, limit.saturating_mul(4).max(100), None);
    let mut entries: Vec<Json> = v
        .get("entries")
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter(|e| e.get("action").and_then(|x| x.as_str()).map(|a| a.starts_with("pricing.")).unwrap_or(false))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if entries.len() > limit {
        entries.truncate(limit);
    }
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("count", Json::Num(entries.len() as f64));
    out.set("entries", Json::Arr(entries));
    out
}

pub fn boms(root: &Path) -> Json {
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("boms", Json::Arr(bom::candidates(root)));
    out
}

pub fn bom_view(root: &Path, path: &str) -> Result<Json, ToolError> {
    if path.trim().is_empty() {
        return Err(err("usage", "缺少 path（BOM 路径）"));
    }
    let (rows, legacy) = bom::load(root, path)?;
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for r in &rows {
        let st = match r.quote_status.as_str() {
            "quoted" => "quoted",
            "listed" => "listed",
            "last_paid" => "last_paid",
            "estimated" => "estimated",
            _ => "unquoted",
        };
        *counts.entry(st).or_insert(0) += 1;
    }
    let mut summary = Json::obj();
    for st in ["quoted", "listed", "last_paid", "estimated", "unquoted"] {
        summary.set(st, Json::Num(*counts.get(st).unwrap_or(&0) as f64));
    }
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("bom", Json::Str(path.to_string()));
    out.set("legacy", Json::Bool(legacy));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("summary", summary);
    out.set("rows", Json::Arr(rows.iter().map(|r| r.to_json()).collect()));
    Ok(out)
}
