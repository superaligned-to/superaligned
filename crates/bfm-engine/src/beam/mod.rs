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
//! use bfm_engine::beam::{Edge, Graph, Options, Seed, search};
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
use std::collections::{BTreeMap, BTreeSet};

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

/// Hit list returned by a walk over `G`.
pub type Hits<G> = Vec<Hit<<G as Graph>::Id, <G as Graph>::Label>>;

#[must_use]
pub fn search<G: Graph>(
    g: &G,
    seeds: &[Seed<G::Id>],
    opts: &Options,
    telemetry: Option<&mut Telemetry>,
) -> Vec<Hit<G::Id, G::Label>> {
    search_until(g, seeds, opts, telemetry, &|| false).unwrap_or_default()
}

/// The walk stopped because `cancel` answered true; nothing it found is
/// returned, since a partial walk is not a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the walk was cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Counters from a bounded walk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkSummary {
    pub nodes_visited: usize,
    pub edges_walked: usize,
    pub stopped_by_max_edges: bool,
}

/// [`search`], polling `cancel` before each node is expanded. A caller whose
/// future is dropped (a request timeout) flips a flag the closure reads, so
/// the thread running the walk stops instead of finishing for nobody.
///
/// # Errors
///
/// [`Cancelled`] when `cancel` answered true.
pub fn search_until<G: Graph>(
    g: &G,
    seeds: &[Seed<G::Id>],
    opts: &Options,
    telemetry: Option<&mut Telemetry>,
    cancel: &dyn Fn() -> bool,
) -> Result<Hits<G>, Cancelled> {
    search_bounded(g, seeds, opts, None, telemetry, cancel).map(|(hits, _)| hits)
}

/// [`search_until`] with an optional hard ceiling `max_edges` on edges
/// examined across the entire walk.
///
/// # Errors
///
/// [`Cancelled`] when `cancel` answered true.
pub fn search_bounded<G: Graph>(
    g: &G,
    seeds: &[Seed<G::Id>],
    opts: &Options,
    max_edges: Option<usize>,
    mut telemetry: Option<&mut Telemetry>,
    cancel: &dyn Fn() -> bool,
) -> Result<(Hits<G>, WalkSummary), Cancelled> {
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
    let mut edges_walked = 0usize;
    let mut stopped_by_max_edges = false;
    let mut edges: Vec<Edge<G::Id, G::Label>> = Vec::new();

    let mut hop = 0usize;
    while hop < opts.max_hops && !frontier.is_empty() && !stopped_by_max_edges {
        let mut next: Vec<Hit<G::Id, G::Label>> = Vec::new();
        let mut culled = 0usize;

        for (pos, cur) in frontier.iter().enumerate() {
            if visited >= opts.max_nodes {
                if let Some(telemetry) = telemetry.as_mut() {
                    telemetry.skipped_by_max_nodes += frontier.len() - pos;
                }
                break;
            }
            if cancel() {
                return Err(Cancelled);
            }
            visited += 1;

            edges.clear();
            g.edges(&cur.id, &mut edges);
            for e in edges.drain(..) {
                if max_edges.is_some_and(|cap| edges_walked >= cap) {
                    stopped_by_max_edges = true;
                    break;
                }
                edges_walked += 1;
                if edges_walked.is_multiple_of(256) && cancel() {
                    return Err(Cancelled);
                }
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
            if stopped_by_max_edges {
                break;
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
            if !stopped_by_max_edges && frontier.is_empty() && sorted_len == 0 && culled == 0 {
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
    Ok((
        kept,
        WalkSummary {
            nodes_visited: visited,
            edges_walked,
            stopped_by_max_edges,
        },
    ))
}

/// One path between two nodes: the nodes in walk order and the label of the
/// edge taken into each node after the first.
#[derive(Clone, Debug, PartialEq)]
pub struct Path<Id, Label> {
    pub nodes: Vec<Id>,
    pub labels: Vec<Label>,
    /// The product of the edge weights along the path.
    pub score: f64,
}

/// What bounds a path search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathLimits {
    /// Paths longer than this many edges are not considered.
    pub max_hops: usize,
    /// Nodes settled before the search gives up.
    pub max_nodes: usize,
    /// Edges examined before the search gives up.
    pub max_edges: usize,
}

/// Why a path search ended without a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPath {
    /// Every route within the limits was walked and none reaches the target.
    Unreachable,
    /// The node or edge budget ran out first, so a path may still exist.
    BudgetSpent,
    Cancelled,
}

struct Step<Id> {
    hops: usize,
    cost: f64,
    id: Id,
}

impl<Id: Ord> PartialEq for Step<Id> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl<Id: Ord> Eq for Step<Id> {}
impl<Id: Ord> PartialOrd for Step<Id> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<Id: Ord> Ord for Step<Id> {
    // Reversed: `BinaryHeap` pops the greatest, and the shortest is wanted.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .hops
            .cmp(&self.hops)
            .then_with(|| other.cost.total_cmp(&self.cost))
            .then_with(|| other.id.cmp(&self.id))
    }
}

/// The path with the fewest edges from `from` to `to`; among equals, the one
/// whose edge weights multiply to the most. Edges of weight 0 or less, or not
/// finite, are not walked. `edges` supplies each edge as [`Graph::edges`] does.
///
/// Deterministic: ties on both measures break on node id.
///
/// # Errors
///
/// [`NoPath`] says why there is none.
pub fn shortest_path<G: Graph>(
    g: &G,
    from: &G::Id,
    to: &G::Id,
    limits: &PathLimits,
    cancel: &dyn Fn() -> bool,
) -> Result<Path<G::Id, G::Label>, NoPath> {
    use std::collections::BinaryHeap;

    let mut settled: BTreeSet<G::Id> = BTreeSet::new();
    let mut found: BTreeMap<G::Id, (usize, f64)> = BTreeMap::new();
    let mut heap = BinaryHeap::new();
    found.insert(from.clone(), (0, 0.0));
    heap.push(Step {
        hops: 0,
        cost: 0.0,
        id: from.clone(),
    });
    let mut parents: BTreeMap<G::Id, (G::Id, G::Label)> = BTreeMap::new();
    let mut edges: Vec<Edge<G::Id, G::Label>> = Vec::new();
    let mut walked_edges = 0usize;
    let mut spent = false;
    while let Some(Step { hops, cost, id }) = heap.pop() {
        if settled.contains(&id) {
            continue;
        }
        if found.get(&id).is_some_and(|best| (hops, cost) != *best) {
            continue;
        }
        if cancel() {
            return Err(NoPath::Cancelled);
        }
        settled.insert(id.clone());
        if id == *to {
            let mut nodes = vec![id.clone()];
            let mut labels = Vec::new();
            let mut at = id;
            while let Some((prev, label)) = parents.get(&at) {
                nodes.push(prev.clone());
                labels.push(label.clone());
                at = prev.clone();
            }
            nodes.reverse();
            labels.reverse();
            return Ok(Path {
                nodes,
                labels,
                score: (-cost).exp(),
            });
        }
        if settled.len() > limits.max_nodes {
            spent = true;
            break;
        }
        if hops >= limits.max_hops {
            continue;
        }
        edges.clear();
        g.edges(&id, &mut edges);
        for e in edges.drain(..) {
            if walked_edges >= limits.max_edges {
                spent = true;
                break;
            }
            walked_edges += 1;
            if walked_edges.is_multiple_of(256) && cancel() {
                return Err(NoPath::Cancelled);
            }
            if !(e.weight.is_finite() && e.weight > 0.0) || settled.contains(&e.to) {
                continue;
            }
            let next = (hops + 1, cost - e.weight.ln());
            let better = found
                .get(&e.to)
                .is_none_or(|&(h, c)| h.cmp(&next.0).then_with(|| c.total_cmp(&next.1)).is_gt());
            if better {
                found.insert(e.to.clone(), next);
                parents.insert(e.to.clone(), (id.clone(), e.label));
                heap.push(Step {
                    hops: next.0,
                    cost: next.1,
                    id: e.to,
                });
            }
        }
        if spent {
            break;
        }
    }
    Err(if spent {
        NoPath::BudgetSpent
    } else {
        NoPath::Unreachable
    })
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

    #[test]
    fn a_cancelled_walk_returns_nothing_instead_of_a_partial_result() {
        let g = chain(8);
        let polls = std::cell::Cell::new(0);
        let cancel = || {
            polls.set(polls.get() + 1);
            polls.get() > 2
        };
        let out = search_until(&g, &[seed(0)], &opts(), None, &cancel);
        assert_eq!(out.err(), Some(Cancelled));
        let never = search_until(&g, &[seed(0)], &opts(), None, &|| false);
        assert!(never.is_ok_and(|hits| !hits.is_empty()));
    }

    fn limits() -> PathLimits {
        PathLimits {
            max_hops: 8,
            max_nodes: 100,
            max_edges: 1000,
        }
    }

    #[test]
    fn the_shortest_path_has_the_fewest_edges_and_then_the_strongest() {
        // 0-1-3 is two hops at 0.5*0.5; 0-2-3 is two hops at 0.9*0.9; 0-4-5-6-3 is longer but strong.
        let g = G(vec![
            (0, 1, 0.5),
            (1, 3, 0.5),
            (0, 2, 0.9),
            (2, 3, 0.9),
            (0, 4, 1.0),
            (4, 5, 1.0),
            (5, 6, 1.0),
            (6, 3, 1.0),
        ]);
        let path = shortest_path(&g, &0, &3, &limits(), &|| false);
        let Ok(path) = path else {
            panic!("a path exists");
        };
        assert_eq!(path.nodes, [0, 2, 3]);
        assert!((path.score - 0.81).abs() < 1e-9);
        assert_eq!(path.labels.len(), 2);
    }

    #[test]
    fn a_path_search_says_why_it_found_nothing() {
        let g = G(vec![(0, 1, 1.0), (1, 2, 1.0), (2, 3, 1.0), (10, 11, 1.0)]);
        assert_eq!(
            shortest_path(&g, &0, &11, &limits(), &|| false),
            Err(NoPath::Unreachable)
        );
        let short = PathLimits {
            max_hops: 2,
            ..limits()
        };
        assert_eq!(
            shortest_path(&g, &0, &3, &short, &|| false),
            Err(NoPath::Unreachable),
            "the hop cap hides a longer route"
        );
        let tight = PathLimits {
            max_nodes: 1,
            ..limits()
        };
        assert_eq!(
            shortest_path(&g, &0, &3, &tight, &|| false),
            Err(NoPath::BudgetSpent)
        );
        assert_eq!(
            shortest_path(&g, &0, &3, &limits(), &|| true),
            Err(NoPath::Cancelled)
        );
        let same = shortest_path(&g, &0, &0, &limits(), &|| false);
        assert!(same.is_ok_and(|p| p.nodes == [0] && p.score == 1.0));
    }

    #[test]
    fn zero_weight_edges_are_not_walked() {
        let g = G(vec![(0, 1, 0.0)]);
        assert_eq!(
            shortest_path(&g, &0, &1, &limits(), &|| false),
            Err(NoPath::Unreachable)
        );
    }

    #[test]
    fn edge_cap_bounds_both_traversal_and_shortest_path() {
        let g = chain(8);
        let mut t = Telemetry::default();
        let out = search_bounded(&g, &[seed(0)], &opts(), Some(2), Some(&mut t), &|| false);
        let Ok((hits, summary)) = out else {
            panic!("should not cancel");
        };
        assert!(summary.stopped_by_max_edges);
        assert_eq!(summary.edges_walked, 2);
        assert!(!t.exhausted);
        assert!(hits.len() <= 3);

        let tight_edges = PathLimits {
            max_edges: 2,
            ..limits()
        };
        assert_eq!(
            shortest_path(&g, &0, &5, &tight_edges, &|| false),
            Err(NoPath::BudgetSpent)
        );
    }

    #[test]
    fn cancellation_fires_inside_wide_adjacency_lists() {
        let g = G((1..=600).map(|i| (0, i, 1.0)).collect());
        let polls = std::cell::Cell::new(0);
        let cancel = || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        };
        assert_eq!(
            search_bounded(&g, &[seed(0)], &opts(), None, None, &cancel).err(),
            Some(Cancelled)
        );
        polls.set(0);
        assert_eq!(
            shortest_path(&g, &0, &600, &limits(), &cancel),
            Err(NoPath::Cancelled)
        );
    }
}
