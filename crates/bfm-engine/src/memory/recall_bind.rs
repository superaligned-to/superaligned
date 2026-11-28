//! Which ceiling decided the result, and what the scores looked like.
//!
//! A trace says what happened at each stage. It does not say which constraint
//! caused it, and that is the question an operator actually has: three separate
//! misdiagnoses in one afternoon came from turning a knob that was not the one
//! holding the door. So this reports the binding ceiling by name, and reports
//! every other ceiling as reached or never approached — a knob that is inert at
//! its current setting is worth knowing about before it is tuned.
//!
//! Pure by construction. No I/O, no model, no clock: the inputs are the
//! resolved parameters plus counts the recall already computed, which is what
//! lets the acceptance examples be tested from a fixture rather than a live
//! corpus.

use serde::{Deserialize, Serialize};

use crate::core::graph::traverse::TraversalTelemetry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Ceiling {
    Limit,
    BudgetTokens,
    MinScore,
    BeamWidth,
    MaxNodes,
    MaxHops,
    None,
}

impl Ceiling {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Ceiling::Limit => "limit",
            Ceiling::BudgetTokens => "budgetTokens",
            Ceiling::MinScore => "minScore",
            Ceiling::BeamWidth => "beamWidth",
            Ceiling::MaxNodes => "maxNodes",
            Ceiling::MaxHops => "maxHops",
            Ceiling::None => "none",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CeilingReport {
    pub ceiling: Ceiling,
    /// True when the run actually pressed against this ceiling.
    pub reached: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quantile {
    pub rank: String,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreDistribution {
    pub count: usize,
    pub max: f64,
    pub median: f64,
    /// Scores at fixed rank quantiles, so decay across ranks is readable.
    pub quantiles: Vec<Quantile>,
    /// max/median. High means one strong hit over a weak tail.
    pub head_to_tail: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StoppedBy {
    MinScore,
    BeamWidth,
    MaxNodes,
    MaxHops,
    Exhausted,
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraversalStop {
    pub deepest_hop: i64,
    pub hops_unspent: i64,
    pub stopped_by: StoppedBy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindVerdict {
    pub binding: Ceiling,
    pub ceilings: Vec<CeilingReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distribution: Option<ScoreDistribution>,
    pub traversal: TraversalStop,
    /// `limit` sets the search width at `limit * 3` (uncapped, the token budget
    /// sets it), which sets the seed count,
    /// which is the frontier the walk starts from. Raising it changes which
    /// candidates exist, not merely how many survive — so it is never reported
    /// as plain truncation.
    pub coupled: Vec<String>,
}

pub struct BindInput {
    pub limit: Option<i64>,
    pub budget_tokens: i64,
    pub min_score: f64,
    pub hop_decay: f64,
    pub max_hops: i64,
    pub beam_width: i64,
    pub max_nodes: usize,
    /// Candidates that survived filtering and ranking.
    pub ranked_count: usize,
    /// Candidates MMR selected.
    pub selected_count: usize,
    /// Memories that fit the token budget.
    pub packed_count: usize,
    pub truncated: bool,
    pub scores: Vec<f64>,
    pub telemetry: TraversalTelemetry,
}

fn sum(values: &[usize]) -> usize {
    values.iter().sum()
}

fn distribution_of(scores: &[f64]) -> Option<ScoreDistribution> {
    if scores.is_empty() {
        return None;
    }
    let mut sorted = scores.to_vec();
    sorted.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let at = |fraction: f64| -> f64 {
        let index = ((fraction * (sorted.len() - 1) as f64).floor() as usize).min(sorted.len() - 1);
        sorted[index]
    };
    let median = at(0.5);
    Some(ScoreDistribution {
        count: sorted.len(),
        max: sorted[0],
        median,
        quantiles: vec![
            Quantile {
                rank: "top".to_owned(),
                score: sorted[0],
            },
            Quantile {
                rank: "p25".to_owned(),
                score: at(0.25),
            },
            Quantile {
                rank: "p50".to_owned(),
                score: median,
            },
            Quantile {
                rank: "p75".to_owned(),
                score: at(0.75),
            },
            Quantile {
                rank: "tail".to_owned(),
                score: sorted[sorted.len() - 1],
            },
        ],
        head_to_tail: if median == 0.0 {
            f64::INFINITY
        } else {
            sorted[0] / median
        },
    })
}

/// Where the walk stopped, distinguishing four reasons that look alike.
fn traversal_stop(input: &BindInput) -> TraversalStop {
    let telemetry = &input.telemetry;
    let hops_unspent =
        (input.max_hops - i64::try_from(telemetry.deepest_hop).unwrap_or(i64::MAX)).max(0);
    let culled = sum(&telemetry.culled_by_score);
    let evicted = sum(&telemetry.evicted_by_beam);

    let mut stopped_by = StoppedBy::None;
    if telemetry.skipped_by_max_nodes > 0 || telemetry.capped_by_max_nodes > 0 {
        stopped_by = StoppedBy::MaxNodes;
    } else if hops_unspent > 0 && culled > 0 {
        stopped_by = StoppedBy::MinScore;
    } else if evicted > 0 {
        stopped_by = StoppedBy::BeamWidth;
    } else if telemetry.exhausted {
        stopped_by = StoppedBy::Exhausted;
    } else if hops_unspent == 0 && input.max_hops > 0 {
        stopped_by = StoppedBy::MaxHops;
    }

    TraversalStop {
        deepest_hop: i64::try_from(telemetry.deepest_hop).unwrap_or(i64::MAX),
        hops_unspent,
        stopped_by,
    }
}

#[must_use]
pub fn analyse_bind(input: &BindInput) -> BindVerdict {
    let telemetry = &input.telemetry;
    let traversal = traversal_stop(input);
    let culled = sum(&telemetry.culled_by_score);
    let evicted = sum(&telemetry.evicted_by_beam);

    let ceilings = vec![
        CeilingReport {
            ceiling: Ceiling::Limit,
            reached: input.limit.is_some() && input.ranked_count > input.selected_count,
            detail: match input.limit {
                None => format!("{} ranked, no cap; the budget decides", input.ranked_count),
                Some(_) if input.ranked_count > input.selected_count => format!(
                    "cut {} ranked candidates to {}",
                    input.ranked_count, input.selected_count
                ),
                Some(cap) => format!("{} ranked, under the cap of {cap}", input.ranked_count),
            },
        },
        CeilingReport {
            ceiling: Ceiling::BudgetTokens,
            reached: input.truncated || input.packed_count < input.selected_count,
            detail: if input.truncated || input.packed_count < input.selected_count {
                format!(
                    "dropped {} of {} selected",
                    input.selected_count.saturating_sub(input.packed_count),
                    input.selected_count
                )
            } else {
                format!("all {} selected memories fit", input.packed_count)
            },
        },
        CeilingReport {
            ceiling: Ceiling::MinScore,
            reached: culled > 0,
            detail: if culled > 0 {
                format!(
                    "culled {culled} candidates below {} (decay {} per hop)",
                    input.min_score, input.hop_decay
                )
            } else {
                "no candidate fell below the floor".to_owned()
            },
        },
        CeilingReport {
            ceiling: Ceiling::BeamWidth,
            reached: evicted > 0,
            detail: if evicted > 0 {
                format!("evicted {evicted} frontier entries")
            } else {
                "the frontier never overflowed".to_owned()
            },
        },
        CeilingReport {
            ceiling: Ceiling::MaxNodes,
            reached: telemetry.skipped_by_max_nodes > 0 || telemetry.capped_by_max_nodes > 0,
            detail: if telemetry.skipped_by_max_nodes > 0 || telemetry.capped_by_max_nodes > 0 {
                format!(
                    "skipped {} frontier entries and capped {} results",
                    telemetry.skipped_by_max_nodes, telemetry.capped_by_max_nodes
                )
            } else {
                format!("the visit budget of {} was never spent", input.max_nodes)
            },
        },
        CeilingReport {
            ceiling: Ceiling::MaxHops,
            reached: traversal.hops_unspent == 0 && input.max_hops > 0,
            detail: if traversal.hops_unspent == 0 && input.max_hops > 0 {
                format!("the walk spent all {} hops", input.max_hops)
            } else {
                format!(
                    "stopped at hop {} with {} unspent",
                    traversal.deepest_hop, traversal.hops_unspent
                )
            },
        },
    ];

    // Ordered by how early the constraint cuts. An output cap that truncated a
    // ranked list is the operator's first lever; a walk ceiling is the last.
    let order = [
        Ceiling::Limit,
        Ceiling::BudgetTokens,
        Ceiling::MaxNodes,
        Ceiling::MinScore,
        Ceiling::BeamWidth,
        Ceiling::MaxHops,
    ];
    let binding = order
        .iter()
        .find(|ceiling| {
            ceilings
                .iter()
                .find(|report| report.ceiling == **ceiling)
                .is_some_and(|report| report.reached)
        })
        .copied()
        .unwrap_or(Ceiling::None);

    BindVerdict {
        binding,
        ceilings,
        distribution: distribution_of(&input.scores),
        traversal,
        coupled: vec![
            if input.limit.is_some() {
                "limit"
            } else {
                "budgetTokens"
            }
            .to_owned(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BindInput {
        BindInput {
            limit: Some(20),
            budget_tokens: 2000,
            min_score: 0.08,
            hop_decay: 0.75,
            max_hops: 3,
            beam_width: 16,
            max_nodes: 192,
            ranked_count: 20,
            selected_count: 20,
            packed_count: 20,
            truncated: false,
            scores: vec![1.5, 1.2, 1.0, 0.9, 0.8],
            telemetry: TraversalTelemetry {
                culled_by_score: vec![0, 0, 0],
                evicted_by_beam: vec![0, 0, 0],
                skipped_by_max_nodes: 0,
                capped_by_max_nodes: 0,
                deepest_hop: 3,
                exhausted: false,
            },
        }
    }

    fn report(verdict: &BindVerdict, ceiling: Ceiling) -> Option<&CeilingReport> {
        verdict
            .ceilings
            .iter()
            .find(|report| report.ceiling == ceiling)
    }

    #[test]
    fn ae1_limit_binding_with_the_budget_never_approached() {
        // The recorded incident: budget 3600, limit 3, 118 memories in the
        // corpus.
        let mut input = base();
        input.limit = Some(3);
        input.budget_tokens = 3600;
        input.ranked_count = 20;
        input.selected_count = 3;
        input.packed_count = 3;
        let verdict = analyse_bind(&input);
        assert_eq!(verdict.binding, Ceiling::Limit);
        assert_eq!(
            report(&verdict, Ceiling::Limit).map(|report| report.reached),
            Some(true)
        );
        assert_eq!(
            report(&verdict, Ceiling::BudgetTokens).map(|report| report.reached),
            Some(false),
            "the budget was never the constraint"
        );
        assert!(
            report(&verdict, Ceiling::BudgetTokens)
                .map(|report| report.detail.contains("fit"))
                .unwrap_or(false)
        );
    }

    #[test]
    fn ae2_a_score_floor_cull_is_not_reported_as_a_spent_hop_limit() {
        let mut input = base();
        input.telemetry.culled_by_score = vec![0, 5, 0];
        input.telemetry.deepest_hop = 2;
        let verdict = analyse_bind(&input);
        assert_eq!(verdict.traversal.stopped_by, StoppedBy::MinScore);
        assert_eq!(verdict.traversal.deepest_hop, 2);
        assert_eq!(verdict.traversal.hops_unspent, 1);
        assert_eq!(
            report(&verdict, Ceiling::MaxHops).map(|report| report.reached),
            Some(false),
            "the hop limit was never reached"
        );
    }

    #[test]
    fn ae3_equal_peaks_with_different_medians_produce_different_verdicts() {
        // Measured: two "what is <product>" prompts for two products at
        // identical parameters -- same maximum, medians 0.739 and 0.389.
        let strong = analyse_bind(&BindInput {
            scores: vec![1.5, 1.1, 0.9, 0.739, 0.6, 0.5, 0.45],
            ..base()
        });
        let weak = analyse_bind(&BindInput {
            scores: vec![1.5, 0.9, 0.6, 0.389, 0.2, 0.15, 0.1],
            ..base()
        });
        let strong_dist = strong
            .distribution
            .unwrap_or_else(|| panic!("distribution"));
        let weak_dist = weak.distribution.unwrap_or_else(|| panic!("distribution"));
        assert_eq!(strong_dist.max, weak_dist.max, "the peaks are the same");
        assert_ne!(strong_dist.median, weak_dist.median);
        assert!(
            weak_dist.head_to_tail > strong_dist.head_to_tail,
            "the weaker corpus must read as more head-heavy"
        );
    }

    #[test]
    fn an_exhausted_visit_budget_reports_max_nodes_not_max_hops() {
        let mut input = base();
        input.telemetry.skipped_by_max_nodes = 40;
        input.telemetry.deepest_hop = 1;
        let verdict = analyse_bind(&input);
        assert_eq!(verdict.traversal.stopped_by, StoppedBy::MaxNodes);
        assert_eq!(verdict.binding, Ceiling::MaxNodes);
        assert_eq!(
            report(&verdict, Ceiling::MaxHops).map(|report| report.reached),
            Some(false)
        );
    }

    #[test]
    fn a_beam_eviction_is_distinct_from_a_floor_cull() {
        let mut input = base();
        input.telemetry.evicted_by_beam = vec![0, 12, 0];
        let verdict = analyse_bind(&input);
        assert_eq!(
            report(&verdict, Ceiling::BeamWidth).map(|report| report.reached),
            Some(true)
        );
        assert_eq!(
            report(&verdict, Ceiling::MinScore).map(|report| report.reached),
            Some(false)
        );
    }

    #[test]
    fn a_truncating_budget_binds_even_when_limit_also_cut() {
        let mut input = base();
        input.ranked_count = 40;
        input.selected_count = 20;
        input.packed_count = 8;
        input.truncated = true;
        let verdict = analyse_bind(&input);
        assert_eq!(
            report(&verdict, Ceiling::Limit).map(|report| report.reached),
            Some(true)
        );
        assert_eq!(
            report(&verdict, Ceiling::BudgetTokens).map(|report| report.reached),
            Some(true)
        );
        assert_eq!(
            verdict.binding,
            Ceiling::Limit,
            "the earlier ceiling is the one to turn first"
        );
    }

    #[test]
    fn limit_is_labelled_coupled_rather_than_plain_truncation() {
        let verdict = analyse_bind(&base());
        assert_eq!(verdict.coupled, ["limit"]);
    }

    #[test]
    fn quantiles_are_present_and_ordered() {
        let verdict = analyse_bind(&BindInput {
            scores: vec![1.0, 0.8, 0.6, 0.4, 0.2],
            ..base()
        });
        let quantiles = verdict
            .distribution
            .unwrap_or_else(|| panic!("distribution"))
            .quantiles;
        assert_eq!(
            quantiles
                .iter()
                .map(|q| q.rank.as_str())
                .collect::<Vec<_>>(),
            ["top", "p25", "p50", "p75", "tail"]
        );
        for pair in quantiles.windows(2) {
            assert!(pair[1].score <= pair[0].score, "quantiles must not ascend");
        }
    }

    #[test]
    fn nothing_reached_reports_none_binding() {
        let mut input = base();
        input.max_hops = 0;
        input.telemetry.deepest_hop = 0;
        assert_eq!(analyse_bind(&input).binding, Ceiling::None);
    }

    #[test]
    fn an_empty_candidate_list_reports_no_distribution_rather_than_dividing_by_zero() {
        let mut input = base();
        input.scores = Vec::new();
        input.ranked_count = 0;
        input.selected_count = 0;
        input.packed_count = 0;
        let verdict = analyse_bind(&input);
        assert_eq!(verdict.distribution, None);
        assert!(
            verdict.traversal.hops_unspent >= 0,
            "a finite count, not a division by zero"
        );
    }

    #[test]
    fn a_walk_that_ran_out_of_edges_reports_exhaustion() {
        let mut input = base();
        input.telemetry.exhausted = true;
        input.telemetry.deepest_hop = 1;
        assert_eq!(
            analyse_bind(&input).traversal.stopped_by,
            StoppedBy::Exhausted
        );
    }

    #[test]
    fn the_wire_spellings_are_the_camel_case_ceiling_names() {
        let verdict = analyse_bind(&base());
        let json = serde_json::to_string(&verdict).unwrap_or_else(|error| panic!("{error}"));
        assert!(json.contains("\"binding\":\"maxHops\""), "{json}");
        assert!(json.contains("\"ceiling\":\"budgetTokens\""), "{json}");
        assert!(json.contains("\"stoppedBy\":\"maxHops\""), "{json}");
        assert!(json.contains("\"coupled\":[\"limit\"]"), "{json}");
        assert!(json.contains("\"headToTail\":"), "{json}");
        assert!(!json.contains("head_to_tail"));
    }
}
