use crate::core::graph::traverse::TraversalHit;
use crate::core::json::{num, obj, s};
use crate::core::rank::DroppedCandidate;
use crate::core::search::port::SearchHit;
use serde_json::Value;

use crate::memory::recall::{RecallResult, RecallTelemetry, RecallTrace, Scored};

use super::settings::{ResolvedSettings, TraceDetail};

fn n(val: f64) -> Value {
    num(val)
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
            .map(|h| {
                let mut e = vec![("id", s(&h.id)), ("score", n(h.score))];
                if let Some(words) = h.matched_words {
                    e.push(("matchedWords", n(words as f64)));
                }
                obj(e)
            })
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
                if let Some(via) = &h.via {
                    e.push(("via", s(via)));
                }
                if let Some(from) = &h.from {
                    e.push(("from", s(from)));
                }
                obj(e)
            })
            .collect(),
    )
}

fn dropped<'a>(list: impl IntoIterator<Item = &'a DroppedCandidate>) -> Value {
    Value::Array(
        list.into_iter()
            .map(|d| obj(vec![("id", s(&d.id)), ("reason", s(&d.reason))]))
            .collect(),
    )
}

fn trace(t: &RecallTrace) -> Value {
    obj(vec![
        ("queryWords", n(t.query_words as f64)),
        ("lexical", hits(&t.lexical)),
        ("merged", hits(&t.merged)),
        ("walk", walk(&t.walk)),
        ("dropped", dropped(&t.dropped)),
        ("ranked", scored(&t.ranked)),
        ("selected", scored(&t.selected)),
    ])
}

fn compact_trace(t: &RecallTrace) -> Value {
    let below = t
        .dropped
        .iter()
        .filter(|d| d.reason == "below_relevance_threshold");
    obj(vec![
        ("queryWords", n(t.query_words as f64)),
        ("dropped", dropped(below)),
        ("selected", scored(&t.selected)),
    ])
}

fn telemetry(t: &RecallTelemetry) -> Value {
    obj(vec![
        ("tokensInjected", n(t.tokens_injected as f64)),
        ("filteredByThreshold", n(t.filtered_by_threshold as f64)),
        ("filteredByWorkspace", n(t.filtered_by_workspace as f64)),
        ("filteredByArchived", n(t.filtered_by_archived as f64)),
        ("filteredByBudget", n(t.filtered_by_budget as f64)),
        ("filteredBySimilarity", n(t.filtered_by_similarity as f64)),
        ("vectorUsed", Value::Bool(t.vector_used)),
        ("vectorDegraded", Value::Bool(t.vector_degraded)),
    ])
}

pub(super) fn recall_json(
    result: &RecallResult,
    settings: &ResolvedSettings,
    detail: TraceDetail,
) -> Value {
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
    if !result.playbook_ids.is_empty() {
        out.push((
            "playbookIds",
            Value::Array(result.playbook_ids.iter().map(|id| s(id)).collect()),
        ));
    }
    out.push(("seedCount", n(result.seed_count as f64)));
    out.push(("expandedCount", n(result.expanded_count as f64)));
    out.push(("telemetry", telemetry(&result.telemetry)));
    match (detail, &result.trace) {
        (TraceDetail::Compact, Some(t)) => out.push(("trace", compact_trace(t))),
        (TraceDetail::Full, Some(t)) => out.push(("trace", trace(t))),
        _ => {}
    }
    out.push(("settings", settings.to_json()));
    obj(out)
}
