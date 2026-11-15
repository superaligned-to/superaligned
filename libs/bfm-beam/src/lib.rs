//! Best-first traversal with a bounded frontier.
//!
//! `max_hops` is a safety ceiling on worst-case work, not how candidates are
//! chosen. Selection is the beam and the score floor: a tenth hop along strong
//! edges is worth more than a second hop along weak ones, and depth alone
//! cannot express that.
//!
//! Deterministic against a fixed graph. Scores decay monotonically along a
//! path, so ties break on id and the same graph always yields the same result.
//!
//! ```
//! use bfm_beam::{Edge, Graph, Options, Seed, search};
//!
//! struct Chain;
//!
//! impl Graph for Chain {
//!     type Id = u32;
//!     type Label = ();
//!
//!     fn edges(&self, from: &u32, out: &mut Vec<Edge<u32, ()>>) {
//!         if *from < 3 {
//!             out.push(Edge { to: from + 1, weight: 0.9, label: () });
//!         }
//!     }
//! }
//!
//! let opts = Options { max_hops: 4, beam_width: 8, min_score: 0.01, max_nodes: 100, hop_decay: 1.0 };
//! let hits = search(&Chain, &[Seed { id: 0, score: 1.0 }], &opts, None);
//! assert_eq!(hits.iter().map(|h| h.id).collect::<Vec<_>>(), [0, 1, 2, 3]);
//! assert_eq!(hits[3].hops, 3);
//! ```

use std::cmp::Ordering;
use std::collections::BTreeMap;

pub struct Edge<Id, Label> {
    pub to: Id,
    pub weight: f64,
    pub label: Label,
}

pub trait Graph {
    type Id: Ord + Clone;
    type Label: Clone;

    fn edges(&self, from: &Self::Id, out: &mut Vec<Edge<Self::Id, Self::Label>>);

    /// Whether a reached node may appear in the result. Nodes that do not
    /// are still walked through.
    fn emits(&self, _id: &Self::Id) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Worst-case depth ceiling. Not the selector.
    pub max_hops: usize,
    /// How many frontier entries survive each expansion. This is the selector.
    pub beam_width: usize,
    /// Paths decaying below this are abandoned.
    pub min_score: f64,
    /// Hard ceiling on candidates returned, and on nodes expanded along the
    /// way. A beam bounds how far discovery spreads, not how wide a single hop
    /// reaches.
    pub max_nodes: usize,
    /// Multiplied in once per hop, on top of edge weight.
    pub hop_decay: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Seed<Id> {
    pub id: Id,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit<Id, Label> {
    pub id: Id,
    pub score: f64,
    pub hops: usize,
    /// The label of the edge that reached this node on its best path.
    pub via: Option<Label>,
    /// The node it was reached from, so a path can be replayed.
    pub from: Option<Id>,
}

/// What the walk refused, and why.
///
/// A walk that ended at hop two looks the same whether the score floor culled
/// the chain, the beam evicted it, or the graph ran out of edges. The walk
/// records them as it goes so a caller can tell them apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Telemetry {
    /// Candidates rejected for scoring below `min_score`, per hop.
    pub culled_by_score: Vec<usize>,
    /// Candidates dropped by the beam when the frontier was cut, per hop.
    pub evicted_by_beam: Vec<usize>,
    /// Frontier entries never expanded because the visit budget ran out.
    pub skipped_by_max_nodes: usize,
    /// Entries the returned list lost to the `max_nodes` cap.
    pub capped_by_max_nodes: usize,
    /// Deepest hop the walk actually reached.
    pub deepest_hop: usize,
    /// True when a hop ended with an empty frontier rather than on a ceiling.
    pub exhausted: bool,
}

fn by_score_then_id<Id: Ord, Label>(a: &Hit<Id, Label>, b: &Hit<Id, Label>) -> Ordering {
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(Ordering::Equal)
        .then_with(|| a.id.cmp(&b.id))
}

#[must_use]
pub fn search<G: Graph>(
    g: &G,
    seeds: &[Seed<G::Id>],
    opts: &Options,
    mut telemetry: Option<&mut Telemetry>,
) -> Vec<Hit<G::Id, G::Label>> {
    let mut best: BTreeMap<G::Id, Hit<G::Id, G::Label>> = BTreeMap::new();
    for seed in seeds {
        let prior = best.get(&seed.id);
        if prior.is_none_or(|prior| prior.score < seed.score) {
            best.insert(
                seed.id.clone(),
                Hit {
                    id: seed.id.clone(),
                    score: seed.score,
                    hops: 0,
                    via: None,
                    from: None,
                },
            );
        }
    }

    let mut frontier: Vec<Hit<G::Id, G::Label>> = best.values().cloned().collect();
    frontier.sort_by(by_score_then_id);
    let mut visited = 0usize;
    let mut edges: Vec<Edge<G::Id, G::Label>> = Vec::new();

    let mut hop = 0usize;
    while hop < opts.max_hops && !frontier.is_empty() {
        let mut next: Vec<Hit<G::Id, G::Label>> = Vec::new();
        let mut culled = 0usize;

        for (pos, cur) in frontier.iter().enumerate() {
            if visited >= opts.max_nodes {
                if let Some(telemetry) = telemetry.as_mut() {
                    telemetry.skipped_by_max_nodes += frontier.len() - pos;
                }
                break;
            }
            visited += 1;

            edges.clear();
            g.edges(&cur.id, &mut edges);
            for e in edges.drain(..) {
                if e.to == cur.id {
                    continue;
                }
                let score = cur.score * e.weight * opts.hop_decay;
                // `!(score >= min_score)` culls a non-finite score; `score < min_score` would let NaN through.
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                let below_floor = !(score >= opts.min_score);
                if below_floor {
                    culled += 1;
                    continue;
                }

                // A node already reached at least this well is not re-expanded;
                // scores only decay along a path, so a later arrival can never
                // improve on it.
                if best.get(&e.to).is_some_and(|prior| prior.score >= score) {
                    continue;
                }

                let reached = Hit {
                    id: e.to.clone(),
                    score,
                    hops: cur.hops + 1,
                    via: Some(e.label),
                    from: Some(cur.id.clone()),
                };
                best.insert(e.to, reached.clone());
                next.push(reached);
            }
        }

        next.sort_by(by_score_then_id);
        let sorted_len = next.len();
        next.truncate(opts.beam_width);
        frontier = next;
        if let Some(telemetry) = telemetry.as_mut() {
            while telemetry.culled_by_score.len() < hop {
                telemetry.culled_by_score.push(0);
            }
            telemetry.culled_by_score.push(culled);
            while telemetry.evicted_by_beam.len() < hop {
                telemetry.evicted_by_beam.push(0);
            }
            telemetry.evicted_by_beam.push(sorted_len - frontier.len());
            if !frontier.is_empty() {
                telemetry.deepest_hop = hop + 1;
            }
            // An empty frontier means the graph ran out, not that a ceiling
            // cut.
            if frontier.is_empty() && sorted_len == 0 && culled == 0 {
                telemetry.exhausted = true;
            }
        }
        hop += 1;
    }

    let mut hits: Vec<Hit<G::Id, G::Label>> = best
        .into_values()
        .filter(|h| g.emits(&h.id))
        .filter(|h| h.hops == 0 || !seeds.iter().any(|s| s.id == h.id))
        .collect();
    hits.sort_by(by_score_then_id);

    // Seeds are never dropped by the ceiling: they outrank anything the walk
    // found, and losing one would make expansion able to shrink the result.
    let mut capped = 0usize;
    let mut kept = Vec::with_capacity(hits.len());
    for (i, h) in hits.into_iter().enumerate() {
        if i >= opts.max_nodes && h.hops != 0 {
            capped += 1;
            continue;
        }
        kept.push(h);
    }
    if let Some(telemetry) = telemetry.as_mut() {
        telemetry.capped_by_max_nodes += capped;
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    struct G(Vec<(u32, u32, f64)>);

    impl Graph for G {
        type Id = u32;
        type Label = u32;

        fn edges(&self, from: &u32, out: &mut Vec<Edge<u32, u32>>) {
            for &(a, b, w) in &self.0 {
                if a == *from {
                    out.push(Edge {
                        to: b,
                        weight: w,
                        label: a,
                    });
                } else if b == *from {
                    out.push(Edge {
                        to: a,
                        weight: w,
                        label: b,
                    });
                }
            }
        }

        fn emits(&self, id: &u32) -> bool {
            *id < 100
        }
    }

    fn opts() -> Options {
        Options {
            max_hops: 4,
            beam_width: 8,
            min_score: 0.01,
            max_nodes: 1000,
            hop_decay: 0.8,
        }
    }

    fn seed(id: u32) -> Seed<u32> {
        Seed { id, score: 1.0 }
    }

    fn chain(n: u32) -> G {
        G((0..n - 1).map(|i| (i, i + 1, 1.0)).collect())
    }

    fn ids(hits: &[Hit<u32, u32>]) -> Vec<u32> {
        hits.iter().map(|h| h.id).collect()
    }

    #[test]
    fn score_is_seed_times_weight_times_decay_per_hop() {
        let hits = search(
            &G(vec![(0, 1, 0.5), (1, 2, 0.5)]),
            &[seed(0)],
            &opts(),
            None,
        );
        let Some(h) = hits.iter().find(|h| h.id == 2) else {
            panic!("node 2 was never reached");
        };
        assert!((h.score - 0.5 * 0.8 * 0.5 * 0.8).abs() < 1e-12);
        assert_eq!((h.hops, h.via, h.from), (2, Some(1), Some(1)));
    }

    #[test]
    fn max_hops_bounds_depth_and_zero_returns_only_seeds() {
        let g = chain(8);
        let shallow = search(
            &g,
            &[seed(0)],
            &Options {
                max_hops: 2,
                ..opts()
            },
            None,
        );
        assert!(shallow.iter().all(|h| h.hops <= 2));
        let none = search(
            &g,
            &[seed(0)],
            &Options {
                max_hops: 0,
                ..opts()
            },
            None,
        );
        assert_eq!(ids(&none), [0]);
    }

    #[test]
    fn the_score_floor_abandons_a_decayed_path() {
        let hits = search(
            &chain(10),
            &[seed(0)],
            &Options {
                max_hops: 10,
                min_score: 0.4,
                ..opts()
            },
            None,
        );
        assert!(hits.iter().all(|h| h.score >= 0.4));
        assert!(hits.len() < 10);
    }

    #[test]
    fn nan_scores_are_culled() {
        let g = G(vec![(0, 1, f64::NAN)]);
        let mut t = Telemetry::default();
        let hits = search(&g, &[seed(0)], &opts(), Some(&mut t));
        assert_eq!(ids(&hits), [0]);
        assert_eq!(t.culled_by_score[0], 1);
    }

    #[test]
    fn a_self_loop_is_not_walked() {
        let hits = search(&G(vec![(0, 0, 1.0)]), &[seed(0)], &opts(), None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].hops, 0);
    }

    #[test]
    fn nodes_that_do_not_emit_are_walked_through_but_not_returned() {
        let hits = search(
            &G(vec![(0, 100, 1.0), (100, 1, 1.0)]),
            &[seed(0)],
            &opts(),
            None,
        );
        assert_eq!(ids(&hits), [0, 1]);
    }

    #[test]
    fn a_beam_of_one_still_admits_every_neighbour_of_a_seed() {
        let g = G((1..7).map(|i| (0, i, 1.0)).collect());
        let hits = search(
            &g,
            &[seed(0)],
            &Options {
                beam_width: 1,
                max_hops: 1,
                ..opts()
            },
            None,
        );
        assert_eq!(hits.len(), 7);
    }

    #[test]
    fn the_node_ceiling_bounds_work_and_keeps_seeds() {
        let mut e = Vec::new();
        for a in 0..40 {
            for b in a + 1..40 {
                e.push((a, b, 1.0));
            }
        }
        let o = Options {
            max_hops: 10,
            beam_width: 64,
            min_score: 0.0,
            max_nodes: 5,
            ..opts()
        };
        let mut t = Telemetry::default();
        let hits = search(&G(e), &[seed(0), seed(39)], &o, Some(&mut t));
        assert!(hits.len() < 40);
        assert!(hits.iter().any(|h| h.id == 0) && hits.iter().any(|h| h.id == 39));
        assert!(t.capped_by_max_nodes > 0);
    }

    #[test]
    fn the_best_seed_score_wins_a_duplicate_seed() {
        let s = [Seed { id: 0, score: 0.3 }, Seed { id: 0, score: 0.9 }];
        let hits = search(&G(vec![]), &s, &opts(), None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].score, 0.9);
    }

    #[test]
    fn a_directed_cycle_terminates() {
        let g = G(vec![(0, 1, 1.0), (1, 2, 1.0), (2, 0, 1.0)]);
        let hits = search(
            &g,
            &[seed(0)],
            &Options {
                max_hops: 12,
                min_score: 0.0,
                ..opts()
            },
            None,
        );
        assert_eq!(ids(&hits), [0, 1, 2]);
    }

    #[test]
    fn the_result_is_deterministic_and_ignores_edge_order() {
        let e = vec![(0, 1, 1.0), (1, 2, 1.0), (0, 2, 0.35)];
        let mut r = e.clone();
        r.reverse();
        let a = search(&G(e), &[seed(0)], &opts(), None);
        assert_eq!(a, search(&G(r), &[seed(0)], &opts(), None));
    }

    #[test]
    fn telemetry_tells_a_cull_from_a_beam_eviction_and_an_exhausted_walk() {
        let mut e = Vec::new();
        for i in 1..=6 {
            e.push((0, i, 0.9));
            e.push((0, i + 10, 0.35));
        }
        let o = Options {
            max_hops: 2,
            beam_width: 2,
            min_score: 0.5,
            hop_decay: 1.0,
            ..opts()
        };
        let mut t = Telemetry::default();
        let _ = search(&G(e), &[seed(0)], &o, Some(&mut t));
        assert_eq!(t.culled_by_score[0], 6);
        assert_eq!(t.evicted_by_beam[0], 4);

        let mut t = Telemetry::default();
        let _ = search(&G(vec![]), &[seed(0)], &opts(), Some(&mut t));
        assert!(t.exhausted);
        assert_eq!(t.deepest_hop, 0);
    }

    #[test]
    fn a_spent_visit_budget_is_recorded() {
        let g = G((1..9).map(|i| (i, 50, 1.0)).collect());
        let seeds: Vec<Seed<u32>> = (1..9).map(seed).collect();
        let o = Options {
            max_hops: 3,
            beam_width: 16,
            max_nodes: 2,
            hop_decay: 1.0,
            ..opts()
        };
        let mut t = Telemetry::default();
        let _ = search(&g, &seeds, &o, Some(&mut t));
        assert!(t.skipped_by_max_nodes > 0);
        assert!(t.deepest_hop < 3);
    }
}
