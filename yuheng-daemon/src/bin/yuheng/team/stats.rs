//! 记录与统计（PLAN_v1 §14）。
//!
//! 口径写死在这里，避免前后端各算一套：
//! 完成率 = ok/total；一次通过率 = 一次成功的完成数/完成数；
//! 成本分 = 1 −(本岗位人均 tokens − 最小)/(最大 − 最小)；
//! 采纳率 = 立场与最终裁决一致的次数/出过明确立场的次数；
//! 绩效分 = 0.35×完成 + 0.25×一次通过 + 0.20×成本 + 0.20×采纳，样本 <5 标「样本不足」。

use std::collections::HashMap;

use yuheng_daemon::json::Json;

use crate::team::{self, repo};
use crate::tools::ToolError;

fn s(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn n(v: &Json, key: &str) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn round(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (x * p).round() / p
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|x| x.trim()).unwrap_or("")
}

struct Acc {
    total: f64,
    ok: f64,
    first: f64,
    tokens: f64,
    votes: f64,
    hits: f64,
}

impl Acc {
    fn new() -> Acc {
        Acc { total: 0.0, ok: 0.0, first: 0.0, tokens: 0.0, votes: 0.0, hits: 0.0 }
    }
    fn sample(&self) -> f64 {
        self.total + self.votes
    }
}

fn score(a: &Acc, cost: f64) -> (f64, f64, f64, f64, f64) {
    let completion = if a.total > 0.0 { a.ok / a.total } else { 0.0 };
    let first = if a.ok > 0.0 { a.first / a.ok } else { 0.0 };
    let adoption = if a.votes > 0.0 { a.hits / a.votes } else { 0.0 };
    let total = 0.35 * completion + 0.25 * first + 0.20 * cost + 0.20 * adoption;
    (round(completion, 2), round(first, 2), round(adoption, 2), round(total, 3), cost)
}

pub fn team(_root: &std::path::Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let dim = arg(args, "dim").to_ascii_lowercase();
    let want = |k: &str| dim.is_empty() || dim == "all" || dim == k;

    let c = repo::open()?;
    let project = repo::project_slug();
    let agents = repo::agents(&c, &project)?;
    let names: HashMap<String, (String, String)> = agents
        .iter()
        .map(|a| (s(a, "agent_id"), (s(a, "name"), s(a, "role_title"))))
        .collect();

    let mut out = Json::obj();
    out.set("project", Json::Str(project.clone()));
    out.set("generated_at", Json::Str(team::iso_local(team::now_ts())));

    if want("slots") {
        let slots = repo::slots(&c)?.as_arr().cloned().unwrap_or_default();
        let tasks = repo::stat_tasks(&c, &project)?;
        let opinions = repo::stat_opinions(&c, &project)?;
        let assigns = repo::stat_assignments(&c, &project)?;

        // 先按「岗位 + agent」累计
        let mut acc: HashMap<(String, String), Acc> = HashMap::new();
        for t in &tasks {
            let key = (s(t, "slot_key"), s(t, "agent_id"));
            let e = acc.entry(key).or_insert_with(Acc::new);
            e.total += 1.0;
            e.ok += n(t, "ok");
            e.first += n(t, "first_pass");
            e.tokens += n(t, "tokens");
        }
        for o in &opinions {
            let key = (s(o, "slot_key"), s(o, "agent_id"));
            let e = acc.entry(key).or_insert_with(Acc::new);
            e.votes += 1.0;
            e.hits += n(o, "hit");
        }

        // 成本分要跨岗位归一：先算每个岗位的人均 tokens
        let mut per_slot_tokens: HashMap<String, Vec<f64>> = HashMap::new();
        for ((slot, _), e) in acc.iter() {
            if e.total > 0.0 {
                per_slot_tokens.entry(slot.clone()).or_default().push(e.tokens / e.total);
            }
        }
        let avgs: Vec<f64> = per_slot_tokens
            .values()
            .map(|v| v.iter().sum::<f64>() / v.len().max(1) as f64)
            .collect();
        let min = avgs.iter().cloned().fold(f64::MAX, f64::min);
        let max = avgs.iter().cloned().fold(f64::MIN, f64::max);
        let cost_of = |slot: &str| -> f64 {
            let v = per_slot_tokens.get(slot);
            let avg = match v {
                Some(v) if !v.is_empty() => v.iter().sum::<f64>() / v.len() as f64,
                _ => return 1.0,
            };
            if !min.is_finite() || !max.is_finite() || (max - min).abs() < 1e-9 {
                return 1.0;
            }
            1.0 - (avg - min) / (max - min)
        };

        let mut slot_list = Vec::new();
        for slot in &slots {
            let key = s(slot, "slot_key");
            let mut rows: Vec<Json> = Vec::new();
            let mut best: Option<(f64, Json)> = None;
            for ((sk, agent_id), e) in acc.iter().filter(|((sk, _), _)| *sk == key) {
                let cost = cost_of(sk);
                let (completion, first, adoption, total, cost) = score(e, cost);
                let sample = e.sample();
                let (name, role) = names
                    .get(agent_id)
                    .cloned()
                    .unwrap_or((agent_id.clone(), String::new()));
                let mut o = Json::obj();
                o.set("agent_id", Json::Str(agent_id.clone()));
                o.set("name", Json::Str(name));
                o.set("role", Json::Str(role));
                o.set("tasks", Json::Num(e.total));
                o.set("ok", Json::Num(e.ok));
                o.set("tokens", Json::Num(e.tokens));
                o.set("sample", Json::Num(sample));
                o.set("insufficient", Json::Bool(sample < 5.0));
                o.set("completion", Json::Num(completion));
                o.set("first_pass", Json::Num(first));
                o.set("cost_score", Json::Num(round(cost, 2)));
                o.set("adoption", Json::Num(adoption));
                o.set("score", Json::Num(total));
                if sample >= 5.0 && best.as_ref().map(|(b, _)| total > *b).unwrap_or(true) {
                    best = Some((total, o.clone()));
                }
                rows.push(o);
            }
            rows.sort_by(|a, b| {
                n(b, "score")
                    .partial_cmp(&n(a, "score"))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            let holders: Vec<String> = assigns
                .iter()
                .filter(|a| s(a, "slot_key") == key && n(a, "to_ts") <= 0.0)
                .map(|a| s(a, "agent_id"))
                .collect();

            let mut o = Json::obj();
            o.set("slot_key", Json::Str(key.clone()));
            o.set("title", Json::Str(s(slot, "title")));
            o.set("holders", Json::Arr(holders.into_iter().map(Json::Str).collect()));
            o.set("agents", Json::Arr(rows));
            if let Some((_, b)) = best {
                o.set("best", b);
            }
            slot_list.push(o);
        }
        out.set("slots", Json::Arr(slot_list));
    }

    if want("funnel") {
        let mut funnel = Json::obj();
        funnel.set(
            "events",
            repo::event_status_counts(&c, &project).unwrap_or_else(|_| Json::obj()),
        );
        funnel.set(
            "tasks",
            repo::task_state_counts(&c).unwrap_or_else(|_| Json::obj()),
        );
        let rows = repo::decisions(&c, &project, "", 500).unwrap_or_default();
        let mut by_state: HashMap<String, f64> = HashMap::new();
        for it in &rows {
            *by_state.entry(s(it, "state")).or_insert(0.0) += 1.0;
        }
        let mut ds = Json::obj();
        let mut keys: Vec<String> = by_state.keys().cloned().collect();
        keys.sort();
        for k in keys {
            ds.set(&k, Json::Num(*by_state.get(&k).unwrap_or(&0.0)));
        }
        funnel.set("decisions", ds);
        funnel.set(
            "outbox",
            Json::Arr(repo::stat_outbox_states(&c).unwrap_or_default()),
        );
        funnel.set(
            "thread",
            Json::Arr(repo::stat_thread_decisions(&c, &project).unwrap_or_default()),
        );
        out.set("funnel", funnel);
    }

    if want("talk") {
        let mut talk = Json::obj();
        talk.set(
            "rooms",
            Json::Arr(repo::stat_msg_rooms(&c, &project).unwrap_or_default()),
        );
        talk.set(
            "senders",
            Json::Arr(repo::stat_msg_senders(&c, &project).unwrap_or_default()),
        );
        out.set("talk", talk);
    }

    if want("cost") {
        let tasks = repo::stat_tasks(&c, &project)?;
        let mut by_slot: HashMap<String, f64> = HashMap::new();
        let mut total = 0.0;
        for t in &tasks {
            *by_slot.entry(s(t, "slot_key")).or_insert(0.0) += n(t, "tokens");
            total += n(t, "tokens");
        }
        let mut list = Vec::new();
        let mut keys: Vec<String> = by_slot.keys().cloned().collect();
        keys.sort();
        for k in keys {
            let mut o = Json::obj();
            o.set("slot_key", Json::Str(k.clone()));
            o.set("tokens", Json::Num(*by_slot.get(&k).unwrap_or(&0.0)));
            list.push(o);
        }
        let mut cost = Json::obj();
        cost.set("total_tokens", Json::Num(total));
        cost.set("by_slot", Json::Arr(list));
        out.set("cost", cost);
    }

    out.set("dim", Json::Str(if dim.is_empty() { "all".to_string() } else { dim }));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_matches_formula() {
        let a = Acc { total: 4.0, ok: 3.0, first: 2.0, tokens: 100.0, votes: 2.0, hits: 1.0 };
        let (completion, first, adoption, total, _) = score(&a, 0.5);
        assert_eq!(completion, 0.75);
        assert_eq!(first, 0.67);
        assert_eq!(adoption, 0.5);
        assert_eq!(total, 0.629); // 0.2625 + 0.1667 + 0.10 + 0.10
    }

    #[test]
    fn sample_counts_tasks_and_votes() {
        let a = Acc { total: 3.0, ok: 1.0, first: 1.0, tokens: 0.0, votes: 1.0, hits: 0.0 };
        assert_eq!(a.sample(), 4.0);
    }

    #[test]
    fn round_is_stable() {
        assert_eq!(round(0.66666, 2), 0.67);
        assert_eq!(round(0.5885, 3), 0.589);
    }
}
