use std::collections::BTreeMap;

use crate::core::graph::traverse::TraversalOptions;
use crate::core::json::num;
use crate::core::rank::DEFAULT_MIN_RELEVANCE;
use crate::service::service::clamp;
use serde_json::Value;

const RANGES: [(&str, f64, f64); 8] = [
    ("budgetTokens", 32.0, 100000.0),
    ("limit", 1.0, 200.0),
    ("maxHops", 0.0, 12.0),
    ("beamWidth", 0.0, 512.0),
    ("minScore", 0.0, 1.0),
    ("hopDecay", 0.01, 1.0),
    ("mmrLambda", 0.0, 1.0),
    ("minRelevance", 0.0, 1.0),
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
    pub min_relevance: f64,
    pub strict_workspace: bool,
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
                ("minRelevance".to_owned(), num(self.min_relevance)),
                (
                    "strictWorkspace".to_owned(),
                    Value::Bool(self.strict_workspace),
                ),
            ]
            .into_iter()
            .collect(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskContextMode {
    Record,
    Use,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceDetail {
    Off,
    Compact,
    Full,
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
    pub min_relevance: Option<f64>,
    pub trace: bool,
    pub full_trace: bool,
    pub include_derived: bool,
    pub include_archived: bool,
    pub include_candidates: bool,
    pub exclude_same_session: bool,
    pub strict_workspace: Option<bool>,
    pub include_source: Option<bool>,
    pub include_context: Option<bool>,
    pub include_playbooks: Option<bool>,
    pub channels: Option<Vec<String>>,
    pub context_tags: Option<BTreeMap<String, String>>,
    pub task_context: Option<TaskContextMode>,
}

fn range_of(key: &str) -> (f64, f64) {
    RANGES
        .iter()
        .find(|(k, ..)| *k == key)
        .map_or((f64::MIN, f64::MAX), |(_, lo, hi)| (*lo, *hi))
}

const RECALL_TOKEN_BUDGET: f64 = 4000.0;
const RECALL_MAX_RESULTS: f64 = 0.0;
const GRAPH_MAX_HOPS: f64 = 3.0;
const GRAPH_BEAM_WIDTH: f64 = 16.0;
const GRAPH_MIN_SCORE: f64 = 0.08;
const GRAPH_HOP_DECAY: f64 = 0.75;
const MMR_LAMBDA: f64 = 0.7;
const DEFAULT_STRICT_WORKSPACE: bool = true;

fn global_settings() -> ResolvedSettings {
    ResolvedSettings {
        budget_tokens: RECALL_TOKEN_BUDGET,
        limit: RECALL_MAX_RESULTS,
        max_hops: GRAPH_MAX_HOPS,
        beam_width: GRAPH_BEAM_WIDTH,
        min_score: GRAPH_MIN_SCORE,
        hop_decay: GRAPH_HOP_DECAY,
        mmr_lambda: MMR_LAMBDA,
        min_relevance: DEFAULT_MIN_RELEVANCE,
        strict_workspace: DEFAULT_STRICT_WORKSPACE,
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
        limit: match req.limit {
            Some(0.0) => 0.0,
            other => one("limit", other, base.limit),
        },
        max_hops: one("maxHops", req.max_hops, base.max_hops),
        beam_width: one("beamWidth", req.beam_width, base.beam_width),
        min_score: one("minScore", req.min_score, base.min_score),
        hop_decay: one("hopDecay", req.hop_decay, base.hop_decay),
        mmr_lambda: one("mmrLambda", req.mmr_lambda, base.mmr_lambda),
        min_relevance: one("minRelevance", req.min_relevance, base.min_relevance),
        strict_workspace: req.strict_workspace.unwrap_or(base.strict_workspace),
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
    fn the_request_wins_over_the_defaults_within_the_ranges() {
        let base = recall_settings(&RecallOverrides::default());
        assert_eq!(
            (base.limit, base.max_hops, base.beam_width),
            (RECALL_MAX_RESULTS, GRAPH_MAX_HOPS, GRAPH_BEAM_WIDTH)
        );
        let asked = RecallOverrides {
            limit: Some(500.0),
            max_hops: Some(1.0),
            min_relevance: Some(1.5),
            strict_workspace: Some(false),
            ..RecallOverrides::default()
        };
        let got = recall_settings(&asked);
        assert_eq!((got.limit, got.max_hops), (200.0, 1.0));
        assert_eq!(got.min_relevance, 1.0);
        assert!(!got.strict_workspace);
        assert_eq!(base.min_relevance, DEFAULT_MIN_RELEVANCE);
        assert!(base.strict_workspace);
        let unlimited = recall_settings(&RecallOverrides {
            limit: Some(0.0),
            ..RecallOverrides::default()
        });
        assert_eq!(unlimited.limit, 0.0);
        let clamped_low = recall_settings(&RecallOverrides {
            limit: Some(-2.0),
            ..RecallOverrides::default()
        });
        assert_eq!(clamped_low.limit, 1.0);
    }

    #[test]
    fn the_node_cap_derives_from_the_beam_and_the_hops() {
        let r = recall_settings(&RecallOverrides::default());
        assert_eq!(graph_options_of(&r, None).max_nodes, 192);
        assert_eq!(graph_options_of(&r, Some(10.0)).max_nodes, 10);
        assert_eq!(graph_options_of(&r, Some(1e9)).max_nodes, 4096);
    }
}
