//! 观点卡契约 `opinion.card@1`（PC-28 / PC-50）。
//!
//! 所有返回给用户的卡片（建议卡、评审卡、决定卡、意见卡）的最小契约：
//!   - `headline`：一句话结论，≤40 字，放最上面
//!   - `recommendation`：推荐路线/选项 + 一句理由
//!   - `options[]`：备选方案与各自代价（至少 1 条，每条要有 label + cost）
//!   - `doc_path`：详细文档路径，必填（相对项目根，`.md`，禁止绝对路径与 `..`）
//!   - `need_user`：是否需要用户拍板
//!
//! 缺任一必填字段判无效。旧决定卡按兼容规则补齐视图字段（只读不改原卡）。

use std::fs;
use std::path::Path;

use crate::json::Json;

pub const SCHEMA: &str = "opinion.card@1";
pub const HEADLINE_MAX: usize = 40;

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// 校验一张观点卡；返回问题列表，空表示有效。
pub fn validate_card(v: &Json) -> Vec<String> {
    let mut e: Vec<String> = Vec::new();
    if !matches!(v, Json::Obj(_)) {
        return vec!["卡片必须是 JSON 对象".into()];
    }
    if s(v, "schema") != SCHEMA {
        e.push(format!("schema 必须是 {}", SCHEMA));
    }
    if s(v, "id").trim().is_empty() {
        e.push("缺少 id".into());
    }
    if s(v, "title").trim().is_empty() {
        e.push("缺少 title".into());
    }
    let headline = s(v, "headline");
    let h = headline.trim();
    if h.is_empty() {
        e.push("缺少 headline（一句话结论，≤40 字）".into());
    } else if h.chars().count() > HEADLINE_MAX {
        e.push(format!(
            "headline 超过 {} 字（当前 {} 字）",
            HEADLINE_MAX,
            h.chars().count()
        ));
    }
    if s(v, "recommendation").trim().is_empty() {
        e.push("缺少 recommendation（推荐路线/选项 + 一句理由）".into());
    }
    match v.get("options").and_then(|x| x.as_arr()) {
        None => e.push("缺少 options（备选与代价）".into()),
        Some(arr) => {
            if arr.is_empty() {
                e.push("options 至少要有 1 条".into());
            }
            for (i, o) in arr.iter().enumerate() {
                if s(o, "label").trim().is_empty() {
                    e.push(format!("options[{}] 缺少 label", i));
                }
                if o.get("cost").and_then(|x| x.as_str()).is_none() {
                    e.push(format!("options[{}] 缺少 cost（代价）", i));
                }
            }
        }
    }
    let dp = s(v, "doc_path");
    if dp.trim().is_empty() {
        e.push("缺少 doc_path（详细文档路径必填）".into());
    } else {
        check_doc_path(&dp, &mut e);
    }
    if v.get("need_user").and_then(|x| x.as_bool()).is_none() {
        e.push("need_user 必须是布尔值".into());
    }
    e
}

/// 详细文档路径安全检查：相对项目根、以 .md 结尾、不含 `..` 与盘符。
pub fn check_doc_path(dp: &str, out: &mut Vec<String>) {
    let p = dp.trim();
    if p.contains("..") {
        out.push("doc_path 不允许含 ..".into());
    }
    if p.starts_with('/') || p.starts_with('\\') || (p.len() >= 2 && p.as_bytes()[1] == b':') {
        out.push("doc_path 必须是相对项目根的路径".into());
    }
    if !p.to_ascii_lowercase().ends_with(".md") {
        out.push("doc_path 必须指向 .md 详细文档".into());
    }
}

/// 从问题/结论生成 ≤40 字的 headline（超长时截到 39 字 + 省略号）。
pub fn headline_from(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= HEADLINE_MAX {
        return clean;
    }
    let mut cut: String = chars[..HEADLINE_MAX - 1].iter().collect();
    cut.push('…');
    cut
}

/// 卡片 id / 文件名安全化：只留字母数字与 `_ - .`。
pub fn safe_id(id: &str) -> String {
    let out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.trim_matches('.').is_empty() {
        "card".to_string()
    } else {
        out
    }
}

/// 详细文档约定路径：`.yuheng/cards/<YYYYMMDD>/<id>.md`。
pub fn doc_path_for(day: &str, id: &str) -> String {
    format!(".yuheng/cards/{}/{}.md", day, safe_id(id))
}

/// 把一张观点卡渲染成详细文档（Markdown）。摘要必须与卡片一致，不另造数据。
pub fn render_doc(card: &Json) -> String {
    let mut out = String::new();
    let title = s(card, "title");
    let headline = s(card, "headline");
    out.push_str(&format!("# {}\n\n", if title.trim().is_empty() { "观点卡" } else { title.trim() }));
    out.push_str(&format!("> {}", headline.trim()));
    out.push_str("\n\n");
    out.push_str(&format!("- 卡片 id：`{}`\n", s(card, "id")));
    out.push_str(&format!("- 契约：`{}`\n", SCHEMA));
    let need_user = card.get("need_user").and_then(|x| x.as_bool()).unwrap_or(false);
    out.push_str(&format!(
        "- 是否需用户拍板：{}\n",
        if need_user { "是" } else { "否" }
    ));
    let source = s(card, "source");
    if !source.trim().is_empty() {
        out.push_str(&format!("- 来源：{}\n", source.trim()));
    }
    let created = s(card, "created_at");
    if !created.trim().is_empty() {
        out.push_str(&format!("- 创建时间：{}\n", created.trim()));
    }
    out.push('\n');

    out.push_str("## 推荐\n\n");
    let rec = s(card, "recommendation");
    out.push_str(if rec.trim().is_empty() { "—" } else { rec.trim() });
    out.push_str("\n\n");

    out.push_str("## 备选与代价\n\n");
    match card.get("options").and_then(|x| x.as_arr()) {
        Some(arr) if !arr.is_empty() => {
            out.push_str("| 选项 | 说明 | 好处 | 代价 | 风险 |\n|---|---|---|---|---|\n");
            for o in arr {
                let id = s(o, "id");
                let label = s(o, "label");
                let name = if label.trim().is_empty() { id.clone() } else { label.clone() };
                let rec_mark = if o.get("recommended").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "（推荐）"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "| {} {} | {} | {} | {} | {} |\n",
                    cell(&name),
                    rec_mark,
                    cell(&s(o, "desc")),
                    cell(&s(o, "pros")),
                    cell(&s(o, "cost")),
                    cell(&s(o, "cons")),
                ));
            }
            out.push('\n');
        }
        _ => out.push_str("—\n\n"),
    }

    let impact = s(card, "impact");
    if !impact.trim().is_empty() {
        out.push_str("## 影响面\n\n");
        out.push_str(impact.trim());
        out.push_str("\n\n");
    }
    if let Some(risks) = card.get("risks").and_then(|x| x.as_arr()) {
        if !risks.is_empty() {
            out.push_str("## 风险\n\n");
            for r in risks {
                if let Some(t) = r.as_str() {
                    out.push_str(&format!("- {}\n", t));
                }
            }
            out.push('\n');
        }
    }
    // 决定卡附加信息：主策划意见、分歧、各角色意见、证据、截止时间
    let planner_opinion = s(card, "planner_opinion");
    if !planner_opinion.trim().is_empty() {
        out.push_str("## 主策划意见\n\n");
        out.push_str(planner_opinion.trim());
        out.push_str("\n\n");
    }
    let disagreement = s(card, "disagreement");
    if !disagreement.trim().is_empty() {
        out.push_str("## 分歧摘要\n\n");
        out.push_str(disagreement.trim());
        out.push_str("\n\n");
    }
    if let Some(ops) = card.get("opinions").and_then(|x| x.as_arr()) {
        if !ops.is_empty() {
            out.push_str("## 各方意见\n\n");
            for o in ops {
                out.push_str(&format!(
                    "- **{}**（{}，置信 {}）：{}\n",
                    s(o, "role").if_empty_then(&s(o, "agent_id")),
                    s(o, "stance"),
                    s(o, "confidence"),
                    s(o, "text"),
                ));
            }
            out.push('\n');
        }
    }
    if let Some(ev) = card.get("evidence").and_then(|x| x.as_arr()) {
        if !ev.is_empty() {
            out.push_str("## 证据\n\n");
            for x in ev {
                out.push_str(&format!("- `{}` {}\n", s(x, "path"), s(x, "quote")));
            }
            out.push('\n');
        }
    }
    let due = s(card, "due");
    if !due.trim().is_empty() {
        out.push_str(&format!("## 截止\n\n{}\n", due.trim()));
    }
    out
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

trait IfEmpty {
    fn if_empty_then(&self, other: &str) -> String;
}
impl IfEmpty for String {
    fn if_empty_then(&self, other: &str) -> String {
        if self.trim().is_empty() {
            other.to_string()
        } else {
            self.clone()
        }
    }
}

/// 写入详细文档（出卡前调用）；返回相对路径。只有带合法 `doc_path` 的卡才允许写。
pub fn write_doc(root: &Path, card: &Json) -> Result<String, String> {
    let mut e = Vec::new();
    let dp = s(card, "doc_path");
    if dp.trim().is_empty() {
        return Err("缺少 doc_path，无法写详细文档".into());
    }
    check_doc_path(&dp, &mut e);
    if !e.is_empty() {
        return Err(e.join("；"));
    }
    let rel = dp.trim().replace('\\', "/");
    let path = root.join(&rel);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|err| format!("建详细文档目录失败: {}", err))?;
    }
    fs::write(&path, render_doc(card)).map_err(|err| format!("写详细文档失败: {}", err))?;
    Ok(rel)
}

/// 把一张（新或旧的）决定卡适配为观点卡视图：缺 headline / recommendation / need_user 等时按兼容规则补齐。
/// 只读：不修改原卡，不编造 doc_path（旧卡没有就留空，由界面提示「旧卡无详细文档」）。
pub fn adapt_decision(card: &Json) -> Json {
    let mut out = Json::obj();
    if let Some(items) = card.as_obj() {
        for (k, v) in items {
            out.set(k, v.clone());
        }
    }
    out.set("schema", Json::Str(SCHEMA.into()));

    let id = s(card, "id");
    let question = s(card, "question");
    if s(card, "title").trim().is_empty() {
        out.set(
            "title",
            Json::Str(if question.trim().is_empty() {
                "决定卡".to_string()
            } else {
                question.clone()
            }),
        );
    }
    if s(card, "headline").trim().is_empty() {
        let src = if !question.trim().is_empty() {
            question.clone()
        } else {
            s(card, "planner_opinion")
        };
        out.set("headline", Json::Str(headline_from(&src)));
    }

    let opts = card
        .get("options")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let label_of = |oid: &str| -> String {
        opts.iter()
            .find(|o| s(o, "id") == oid)
            .map(|o| s(o, "label"))
            .filter(|x| !x.trim().is_empty())
            .unwrap_or_else(|| oid.to_string())
    };
    let rec_id = {
        let r = s(card, "planner_recommendation");
        if !r.trim().is_empty() {
            r
        } else {
            s(card, "default")
        }
    };
    if s(card, "recommendation").trim().is_empty() {
        let mut rec = if rec_id.trim().is_empty() {
            "按默认方案推进".to_string()
        } else {
            format!("推荐 {}（{}）", rec_id, label_of(&rec_id))
        };
        let why = s(card, "planner_opinion");
        if !why.trim().is_empty() {
            rec.push_str(&format!("：{}", why));
        }
        out.set("recommendation", Json::Str(rec));
    }

    let mut new_opts: Vec<Json> = Vec::new();
    for o in &opts {
        let oid = s(o, "id");
        let mut x = Json::obj();
        if let Some(items) = o.as_obj() {
            for (k, v) in items {
                x.set(k, v.clone());
            }
        }
        if s(&x, "label").trim().is_empty() {
            x.set(
                "label",
                Json::Str(if oid.trim().is_empty() {
                    "选项".to_string()
                } else {
                    oid.clone()
                }),
            );
        }
        if x.get("cost").and_then(|v| v.as_str()).is_none() {
            x.set("cost", Json::Str(String::new()));
        }
        if !rec_id.trim().is_empty() && oid == rec_id {
            x.set("recommended", Json::Bool(true));
        }
        new_opts.push(x);
    }
    out.set("options", Json::Arr(new_opts));

    if out.get("need_user").and_then(|x| x.as_bool()).is_none() {
        let pending = s(card, "state") == "pending" || s(card, "state").is_empty();
        out.set("need_user", Json::Bool(pending));
    }
    if s(&out, "source").trim().is_empty() {
        out.set("source", Json::Str("team.decision".into()));
    }
    if out.get("doc_path").and_then(|x| x.as_str()).is_none() {
        out.set("doc_path", Json::Str(String::new()));
    }
    out.set("card_id", Json::Str(id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Json {
        let mut o = Json::obj();
        o.set("schema", Json::Str(SCHEMA.into()));
        o.set("id", Json::Str("card_1".into()));
        o.set("title", Json::Str("要不要加散热片".into()));
        o.set("headline", Json::Str("建议加装 2mm 铝散热片，温度可降 8℃".into()));
        o.set("recommendation", Json::Str("推荐方案 A：成本最低、当天可改".into()));
        let mut opt = Json::obj();
        opt.set("label", Json::Str("方案 A：加散热片".into()));
        opt.set("cost", Json::Str("约 3 元，半天工时".into()));
        opt.set("pros", Json::Str("降温 8℃".into()));
        opt.set("recommended", Json::Bool(true));
        o.set("options", Json::Arr(vec![opt]));
        o.set("doc_path", Json::Str(".yuheng/cards/20261216/card_1.md".into()));
        o.set("need_user", Json::Bool(true));
        o
    }

    #[test]
    fn good_card_is_valid() {
        assert!(validate_card(&good()).is_empty(), "{:?}", validate_card(&good()));
    }

    #[test]
    fn missing_headline_is_invalid() {
        let mut c = good();
        c.set("headline", Json::Str(String::new()));
        let errs = validate_card(&c);
        assert!(errs.iter().any(|x| x.contains("headline")), "{:?}", errs);
        let mut c2 = good();
        if let Json::Obj(items) = &mut c2 {
            items.retain(|(k, _)| k != "headline");
        }
        let errs2 = validate_card(&c2);
        assert!(errs2.iter().any(|x| x.contains("headline")), "{:?}", errs2);
    }

    #[test]
    fn missing_doc_path_is_invalid() {
        let mut c = good();
        if let Json::Obj(items) = &mut c {
            items.retain(|(k, _)| k != "doc_path");
        }
        let errs = validate_card(&c);
        assert!(errs.iter().any(|x| x.contains("doc_path")), "{:?}", errs);
        let mut c2 = good();
        c2.set("doc_path", Json::Str("../outside.md".into()));
        assert!(validate_card(&c2).iter().any(|x| x.contains("doc_path")));
        let mut c3 = good();
        c3.set("doc_path", Json::Str("C:/tmp/a.md".into()));
        assert!(validate_card(&c3).iter().any(|x| x.contains("doc_path")));
    }

    #[test]
    fn headline_and_options_rules() {
        let mut c = good();
        c.set("headline", Json::Str("字".repeat(41)));
        assert!(validate_card(&c).iter().any(|x| x.contains("40")));
        c.set("headline", Json::Str("字".repeat(40)));
        assert!(validate_card(&c).is_empty());

        let mut c2 = good();
        let mut opt = Json::obj();
        opt.set("label", Json::Str("只有名字没有代价".into()));
        c2.set("options", Json::Arr(vec![opt]));
        let errs = validate_card(&c2);
        assert!(errs.iter().any(|x| x.contains("cost")), "{:?}", errs);

        let mut c3 = good();
        if let Json::Obj(items) = &mut c3 {
            items.retain(|(k, _)| k != "need_user");
        }
        assert!(validate_card(&c3).iter().any(|x| x.contains("need_user")));
    }

    #[test]
    fn headline_from_truncates_to_40() {
        let long = "一".repeat(80);
        let h = headline_from(&long);
        assert!(h.chars().count() <= HEADLINE_MAX);
        assert!(h.ends_with('…'));
        assert_eq!(headline_from("短结论"), "短结论");
    }

    #[test]
    fn old_decision_card_adapts_readable() {
        // 旧卡：没有 headline / doc_path / need_user / recommendation
        let mut old = Json::obj();
        old.set("id", Json::Str("dec_old".into()));
        old.set("question", Json::Str("电池盖用卡扣还是螺钉固定，需要你定一下".into()));
        let mut a = Json::obj();
        a.set("id", Json::Str("A".into()));
        a.set("label", Json::Str("卡扣".into()));
        a.set("cost", Json::Str("".into()));
        let mut b = Json::obj();
        b.set("id", Json::Str("B".into()));
        b.set("label", Json::Str("螺钉".into()));
        b.set("cost", Json::Str("".into()));
        old.set("options", Json::Arr(vec![a, b]));
        old.set("default", Json::Str("A".into()));
        old.set("planner_recommendation", Json::Str("A".into()));
        old.set("planner_opinion", Json::Str("卡扣免工具，代价是跌落易松".into()));
        old.set("state", Json::Str("pending".into()));

        let view = adapt_decision(&old);
        assert_eq!(view.get("schema").and_then(|x| x.as_str()), Some(SCHEMA));
        let h = view.get("headline").and_then(|x| x.as_str()).unwrap_or("");
        assert!(!h.is_empty() && h.chars().count() <= HEADLINE_MAX, "{}", h);
        assert!(view
            .get("recommendation")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("卡扣"));
        assert_eq!(view.get("need_user").and_then(|x| x.as_bool()), Some(true));
        // 旧卡没有详细文档：doc_path 留空，不编造
        assert_eq!(view.get("doc_path").and_then(|x| x.as_str()), Some(""));
        // 原卡不被改动
        assert!(old.get("headline").is_none());
        // 缺 doc_path 的旧卡仍会被校验器标出（只读可看，不出新卡）
        assert!(validate_card(&view).iter().any(|x| x.contains("doc_path")));
    }

    #[test]
    fn doc_path_and_write_doc_roundtrip() {
        let mut c = good();
        c.set("doc_path", Json::Str(doc_path_for("20261216", "card/1:bad")));
        let dp = c.get("doc_path").and_then(|x| x.as_str()).unwrap_or("");
        assert!(validate_card(&c).is_empty(), "{} {:?}", dp, validate_card(&c));
        let dir = std::env::temp_dir().join(format!("yuheng-opinion-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rel = write_doc(&dir, &c).unwrap();
        let full = dir.join(&rel);
        assert!(full.is_file());
        let txt = fs::read_to_string(&full).unwrap();
        assert!(txt.contains("建议加装"));
        assert!(txt.contains("方案 A"));
        let _ = fs::remove_dir_all(&dir);
    }
}
