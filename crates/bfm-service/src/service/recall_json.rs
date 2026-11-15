use bfm_core::graph::traverse::TraversalHit;
use bfm_core::json::num;
use bfm_core::recall::{DroppedCandidate, RecallResult, RecallTrace, Scored};
use bfm_core::search::port::SearchHit;
use serde_json::Value;

use super::agent::ResolvedSettings;

fn s(text: &str) -> Value {
    Value::String(text.to_owned())
}

fn n(val: f64) -> Value {
    num(val)
}

fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn hits(list: &[SearchHit]) -> Value {
    Value::Array(
        list.iter()
            .map(|h| obj(vec![("id", s(&h.id)), ("score", n(h.score))]))
            .collect(),
    )
}

fn scored(list: &[Scored]) -> Value {
    Value::Array(
        list.iter()
            .map(|h| obj(vec![("id", s(&h.id)), ("score", n(h.score))]))
            .collect(),
    )
}

fn walk(list: &[TraversalHit]) -> Value {
    Value::Array(
        list.iter()
            .map(|h| {
                let mut e = vec![
                    ("id", s(&h.id)),
                    ("score", n(h.score)),
                    ("hops", n(h.hops as f64)),
                ];
                if let Some(via) = h.via {
                    e.push(("via", s(via.as_str())));
                }
                if let Some(from) = &h.from {
                    e.push(("from", s(from)));
                }
                obj(e)
            })
            .collect(),
    )
}

fn dropped(list: &[DroppedCandidate]) -> Value {
    Value::Array(
        list.iter()
            .map(|d| obj(vec![("id", s(&d.id)), ("reason", s(&d.reason))]))
            .collect(),
    )
}

fn trace(t: &RecallTrace) -> Value {
    obj(vec![
        ("lexical", hits(&t.lexical)),
        ("vector", hits(&t.vector)),
        ("merged", hits(&t.merged)),
        ("walk", walk(&t.walk)),
        ("dropped", dropped(&t.dropped)),
        ("ranked", scored(&t.ranked)),
        ("selected", scored(&t.selected)),
    ])
}

fn from_serde<T: serde::Serialize>(val: &T) -> Value {
    serde_json::to_string(val)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

pub fn recall_json(result: &RecallResult, settings: &ResolvedSettings, with_trace: bool) -> Value {
    let mut out: Vec<(&str, Value)> = vec![
        ("context", s(&result.context)),
        ("truncated", Value::Bool(result.truncated)),
        (
            "includedMemories",
            Value::Array(
                result
                    .included_memories
                    .iter()
                    .map(|m| obj(vec![("id", s(&m.id)), ("locator", s(&m.locator))]))
                    .collect(),
            ),
        ),
        (
            "omitted",
            Value::Array(result.omitted.iter().map(|o| s(o.as_str())).collect()),
        ),
    ];
    out.push(("degraded", Value::Bool(result.degraded)));
    if let Some(reason) = &result.degraded_reason {
        out.push(("degradedReason", s(reason)));
    }
    out.push(("seedCount", n(result.seed_count as f64)));
    out.push(("expandedCount", n(result.expanded_count as f64)));
    if let Some(bind) = &result.bind {
        out.push(("bind", from_serde(bind)));
    }
    if with_trace && let Some(t) = &result.trace {
        out.push(("trace", trace(t)));
    }
    out.push(("settings", settings.to_json()));
    obj(out)
}
