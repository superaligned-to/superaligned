//! Per-agent recall settings and the observe event names.

use bfm_core::graph::traverse::TraversalOptions;
use bfm_core::json::num;
use serde_json::Value;

pub const OBSERVE_EVENTS: [&str; 4] = [
    "context.resolve",
    "message.received",
    "tool.completed",
    "session.ended",
];

const RANGES: [(&str, f64, f64); 7] = [
    ("budgetTokens", 32.0, 100000.0),
    ("limit", 1.0, 200.0),
    ("maxHops", 0.0, 12.0),
    ("beamWidth", 0.0, 512.0),
    ("minScore", 0.0, 1.0),
    ("hopDecay", 0.01, 1.0),
    ("mmrLambda", 0.0, 1.0),
];

const MAX_NODES_RANGE: (f64, f64) = (1.0, 4096.0);

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSettings {
    pub budget_tokens: f64,
    pub limit: f64,
    pub max_hops: f64,
    pub beam_width: f64,
    pub min_score: f64,
    pub hop_decay: f64,
    pub mmr_lambda: f64,
    pub observe_events: Vec<String>,
}

impl ResolvedSettings {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let num = |v: f64| num(v);
        Value::Object(
            vec![
                ("budgetTokens".to_owned(), num(self.budget_tokens)),
                ("limit".to_owned(), num(self.limit)),
                ("maxHops".to_owned(), num(self.max_hops)),
                ("beamWidth".to_owned(), num(self.beam_width)),
                ("minScore".to_owned(), num(self.min_score)),
                ("hopDecay".to_owned(), num(self.hop_decay)),
                ("mmrLambda".to_owned(), num(self.mmr_lambda)),
                (
                    "observeEvents".to_owned(),
                    Value::Array(
                        self.observe_events
                            .iter()
                            .map(|e| Value::String(e.clone()))
                            .collect(),
                    ),
                ),
            ]
            .into_iter()
            .collect(),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecallOverrides {
    pub limit: Option<f64>,
    pub budget_tokens: Option<f64>,
    pub max_hops: Option<f64>,
    pub beam_width: Option<f64>,
    pub max_nodes: Option<f64>,
    pub min_score: Option<f64>,
    pub hop_decay: Option<f64>,
    pub mmr_lambda: Option<f64>,
    pub trace: bool,
    pub bind: bool,
    pub include_derived: bool,
    pub include_source: Option<bool>,
}

#[must_use]
pub(crate) fn clamp(val: Option<f64>, lo: f64, hi: f64, fallback: f64) -> f64 {
    match val {
        Some(v) if v.is_finite() => v.max(lo).min(hi),
        _ => fallback,
    }
}

fn range_of(key: &str) -> (f64, f64) {
    RANGES
        .iter()
        .find(|(k, ..)| *k == key)
        .map_or((f64::MIN, f64::MAX), |(_, lo, hi)| (*lo, *hi))
}

pub(super) const RECALL_TOKEN_BUDGET: f64 = 4000.0;
pub(super) const RECALL_MAX_RESULTS: f64 = 0.0;
pub(super) const GRAPH_MAX_HOPS: f64 = 3.0;
pub(super) const GRAPH_BEAM_WIDTH: f64 = 16.0;
pub(super) const GRAPH_MIN_SCORE: f64 = 0.08;
pub(super) const GRAPH_HOP_DECAY: f64 = 0.75;
pub(super) const MMR_LAMBDA: f64 = 0.7;

fn global_settings() -> ResolvedSettings {
    ResolvedSettings {
        budget_tokens: RECALL_TOKEN_BUDGET,
        limit: RECALL_MAX_RESULTS,
        max_hops: GRAPH_MAX_HOPS,
        beam_width: GRAPH_BEAM_WIDTH,
        min_score: GRAPH_MIN_SCORE,
        hop_decay: GRAPH_HOP_DECAY,
        mmr_lambda: MMR_LAMBDA,
        observe_events: OBSERVE_EVENTS.iter().map(|e| (*e).to_owned()).collect(),
    }
}

#[must_use]
pub fn recall_settings(req: &RecallOverrides) -> ResolvedSettings {
    let base = global_settings();
    let one = |key: &str, val: Option<f64>, fallback: f64| {
        let (lo, hi) = range_of(key);
        clamp(val, lo, hi, fallback)
    };
    ResolvedSettings {
        budget_tokens: one("budgetTokens", req.budget_tokens, base.budget_tokens),
        limit: one("limit", req.limit, base.limit),
        max_hops: one("maxHops", req.max_hops, base.max_hops),
        beam_width: one("beamWidth", req.beam_width, base.beam_width),
        min_score: one("minScore", req.min_score, base.min_score),
        hop_decay: one("hopDecay", req.hop_decay, base.hop_decay),
        mmr_lambda: one("mmrLambda", req.mmr_lambda, base.mmr_lambda),
        observe_events: base.observe_events,
    }
}

#[must_use]
pub fn graph_options_of(r: &ResolvedSettings, max_nodes: Option<f64>) -> TraversalOptions {
    let derived = (r.beam_width * r.max_hops.max(1.0) * 4.0).max(1.0);
    let nodes = clamp(max_nodes, MAX_NODES_RANGE.0, MAX_NODES_RANGE.1, derived);
    TraversalOptions {
        as_of_ms: 0.0,
        max_hops: r.max_hops as i64,
        beam_width: r.beam_width as usize,
        min_score: r.min_score,
        hop_decay: r.hop_decay,
        max_nodes: nodes as usize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_falls_back_on_anything_but_a_finite_number() {
        assert_eq!(clamp(None, 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(f64::NAN), 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(9.0), 1.0, 5.0, 3.0), 5.0);
        assert_eq!(clamp(Some(-9.0), 1.0, 5.0, 3.0), 1.0);
    }

    #[test]
    fn the_request_wins_over_the_defaults_within_the_ranges() {
        let base = recall_settings(&RecallOverrides::default());
        assert_eq!(
            (base.limit, base.max_hops, base.beam_width),
            (RECALL_MAX_RESULTS, GRAPH_MAX_HOPS, GRAPH_BEAM_WIDTH)
        );
        let asked = RecallOverrides {
            limit: Some(500.0),
            max_hops: Some(1.0),
            ..RecallOverrides::default()
        };
        let got = recall_settings(&asked);
        assert_eq!((got.limit, got.max_hops), (200.0, 1.0));
    }

    #[test]
    fn the_node_cap_derives_from_the_beam_and_the_hops() {
        let r = recall_settings(&RecallOverrides::default());
        assert_eq!(graph_options_of(&r, None).max_nodes, 192);
        assert_eq!(graph_options_of(&r, Some(10.0)).max_nodes, 10);
        assert_eq!(graph_options_of(&r, Some(1e9)).max_nodes, 4096);
    }
}
