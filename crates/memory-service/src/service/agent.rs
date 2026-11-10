use memory_core::graph::traverse::TraversalOptions;
use memory_core::js_json::JsonValue;

use crate::agent_settings::{OBSERVE_EVENTS, RANGES};

use super::settings::Eff;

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
    pub fn to_json(&self) -> JsonValue {
        let num = |v: f64| JsonValue::Number(v);
        JsonValue::Object(vec![
            ("budgetTokens".to_owned(), num(self.budget_tokens)),
            ("limit".to_owned(), num(self.limit)),
            ("maxHops".to_owned(), num(self.max_hops)),
            ("beamWidth".to_owned(), num(self.beam_width)),
            ("minScore".to_owned(), num(self.min_score)),
            ("hopDecay".to_owned(), num(self.hop_decay)),
            ("mmrLambda".to_owned(), num(self.mmr_lambda)),
            (
                "observeEvents".to_owned(),
                JsonValue::Array(
                    self.observe_events
                        .iter()
                        .map(|e| JsonValue::String(e.clone()))
                        .collect(),
                ),
            ),
        ])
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
pub fn clamp(val: Option<f64>, lo: f64, hi: f64, fallback: f64) -> f64 {
    match val {
        Some(v) if v.is_finite() => v.max(lo).min(hi),
        _ => fallback,
    }
}

fn range_of(key: &str) -> (f64, f64) {
    RANGES
        .iter()
        .find(|(k, ..)| *k == key)
        .map_or((f64::MIN, f64::MAX), |(_, lo, hi, _)| (*lo, *hi))
}

fn global_settings(eff: &Eff) -> ResolvedSettings {
    let graph = eff.flag("graph_enabled");
    ResolvedSettings {
        budget_tokens: eff.num("recall_token_budget"),
        limit: eff.num("recall_max_results"),
        max_hops: if graph {
            eff.num("graph_max_hops")
        } else {
            0.0
        },
        beam_width: if graph {
            eff.num("graph_beam_width")
        } else {
            0.0
        },
        min_score: eff.num("graph_min_score"),
        hop_decay: eff.num("graph_hop_decay"),
        mmr_lambda: eff.num("mmr_lambda"),
        observe_events: OBSERVE_EVENTS.iter().map(|e| (*e).to_owned()).collect(),
    }
}

fn override_of<'a>(eff: &'a Eff, token_id: &str) -> Option<&'a JsonValue> {
    eff.get("agent_overrides").and_then(|o| o.get(token_id))
}

fn stored(eff: &Eff, token_id: &str) -> ResolvedSettings {
    let global = global_settings(eff);
    let Some(over) = override_of(eff, token_id) else {
        return global;
    };
    let pick = |key: &str, fallback: f64| {
        over.get(key)
            .and_then(JsonValue::as_f64)
            .unwrap_or(fallback)
    };
    let events = match over.get("observeEvents") {
        Some(JsonValue::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_owned))
            .collect(),
        _ => global.observe_events.clone(),
    };
    ResolvedSettings {
        budget_tokens: pick("budgetTokens", global.budget_tokens),
        limit: pick("limit", global.limit),
        max_hops: pick("maxHops", global.max_hops),
        beam_width: pick("beamWidth", global.beam_width),
        min_score: pick("minScore", global.min_score),
        hop_decay: pick("hopDecay", global.hop_decay),
        mmr_lambda: pick("mmrLambda", global.mmr_lambda),
        observe_events: events,
    }
}

#[must_use]
pub fn resolve_agent_settings(
    eff: &Eff,
    token_id: &str,
    req: &RecallOverrides,
) -> ResolvedSettings {
    let base = stored(eff, token_id);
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

    fn eff(over: &[(&str, JsonValue)]) -> Eff {
        let mut entries = vec![
            ("recall_token_budget".to_owned(), JsonValue::Number(1000.0)),
            ("recall_max_results".to_owned(), JsonValue::Number(10.0)),
            ("graph_enabled".to_owned(), JsonValue::Bool(true)),
            ("graph_max_hops".to_owned(), JsonValue::Number(2.0)),
            ("graph_beam_width".to_owned(), JsonValue::Number(8.0)),
            ("graph_min_score".to_owned(), JsonValue::Number(0.1)),
            ("graph_hop_decay".to_owned(), JsonValue::Number(0.7)),
            ("mmr_lambda".to_owned(), JsonValue::Number(0.5)),
        ];
        for (k, v) in over {
            entries.retain(|(held, _)| held != k);
            entries.push(((*k).to_owned(), v.clone()));
        }
        Eff(entries)
    }

    #[test]
    fn clamp_falls_back_on_anything_but_a_finite_number() {
        assert_eq!(clamp(None, 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(f64::NAN), 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(9.0), 1.0, 5.0, 3.0), 5.0);
        assert_eq!(clamp(Some(-9.0), 1.0, 5.0, 3.0), 1.0);
    }

    #[test]
    fn the_request_wins_over_the_override_which_wins_over_the_global_layer() {
        let overrides = JsonValue::from_json_str(r#"{"tok-a":{"limit":5,"maxHops":1}}"#)
            .unwrap_or(JsonValue::Null);
        let e = eff(&[("agent_overrides", overrides)]);
        let base = resolve_agent_settings(&e, "tok-a", &RecallOverrides::default());
        assert_eq!(
            (base.limit, base.max_hops, base.beam_width),
            (5.0, 1.0, 8.0)
        );
        let asked = RecallOverrides {
            limit: Some(500.0),
            max_hops: Some(3.0),
            ..RecallOverrides::default()
        };
        let got = resolve_agent_settings(&e, "tok-a", &asked);
        assert_eq!((got.limit, got.max_hops), (200.0, 3.0));
        let other = resolve_agent_settings(&e, "tok-b", &RecallOverrides::default());
        assert_eq!(other.limit, 10.0);
    }

    #[test]
    fn a_disabled_graph_zeroes_the_walk() {
        let e = eff(&[("graph_enabled", JsonValue::Bool(false))]);
        let r = resolve_agent_settings(&e, "tok-a", &RecallOverrides::default());
        assert_eq!((r.max_hops, r.beam_width), (0.0, 0.0));
    }

    #[test]
    fn the_node_cap_derives_from_the_beam_and_the_hops() {
        let e = eff(&[]);
        let r = resolve_agent_settings(&e, "tok-a", &RecallOverrides::default());
        assert_eq!(graph_options_of(&r, None).max_nodes, 64);
        assert_eq!(graph_options_of(&r, Some(10.0)).max_nodes, 10);
        assert_eq!(graph_options_of(&r, Some(1e9)).max_nodes, 4096);
    }
}
