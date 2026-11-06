use memory_core::graph::traverse::TraversalHit;
use memory_core::js_json::JsonValue;
use memory_core::recall::{DroppedCandidate, JanitorNotice, RecallResult, RecallTrace, Scored};
use memory_core::search::port::SearchHit;

use super::agent::ResolvedSettings;

fn s(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

fn n(val: f64) -> JsonValue {
    JsonValue::Number(val)
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn hits(list: &[SearchHit]) -> JsonValue {
    JsonValue::Array(
        list.iter()
            .map(|h| obj(vec![("id", s(&h.id)), ("score", n(h.score))]))
            .collect(),
    )
}

fn scored(list: &[Scored]) -> JsonValue {
    JsonValue::Array(
        list.iter()
            .map(|h| obj(vec![("id", s(&h.id)), ("score", n(h.score))]))
            .collect(),
    )
}

fn walk(list: &[TraversalHit]) -> JsonValue {
    JsonValue::Array(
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

fn dropped(list: &[DroppedCandidate]) -> JsonValue {
    JsonValue::Array(
        list.iter()
            .map(|d| obj(vec![("id", s(&d.id)), ("reason", s(&d.reason))]))
            .collect(),
    )
}

fn trace(t: &RecallTrace) -> JsonValue {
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

fn from_serde<T: serde::Serialize>(val: &T) -> JsonValue {
    serde_json::to_string(val)
        .ok()
        .and_then(|text| JsonValue::from_json_str(&text).ok())
        .unwrap_or(JsonValue::Null)
}

pub fn recall_json(
    result: &RecallResult,
    janitor: Option<&JanitorNotice>,
    settings: &ResolvedSettings,
    with_trace: bool,
) -> JsonValue {
    let mut out: Vec<(&str, JsonValue)> = vec![
        ("context", s(&result.context)),
        ("truncated", JsonValue::Bool(result.truncated)),
        (
            "includedMemories",
            JsonValue::Array(
                result
                    .included_memories
                    .iter()
                    .map(|m| obj(vec![("id", s(&m.id)), ("locator", s(&m.locator))]))
                    .collect(),
            ),
        ),
        (
            "omitted",
            JsonValue::Array(result.omitted.iter().map(|o| s(o.as_str())).collect()),
        ),
    ];
    if let Some(j) = janitor {
        out.push((
            "janitor",
            obj(vec![
                ("at", s(&j.at)),
                ("runId", s(&j.run_id)),
                ("archived", n(j.archived as f64)),
                ("entityMerges", n(j.entity_merges as f64)),
            ]),
        ));
    }
    out.push(("degraded", JsonValue::Bool(result.degraded)));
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
