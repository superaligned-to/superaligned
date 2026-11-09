//! Best-first traversal with a bounded frontier (ported from
//! `apps/server/src/graph/traverse.ts`).
//!
//! `maxHops` is a safety ceiling on worst-case work, not how candidates are
//! chosen. Selection is the beam and the score floor: a tenth hop along strong
//! edges is worth more than a second hop along weak ones, and depth alone
//! cannot express that. Raising maxHops without widening the beam therefore
//! changes very little, which is the point.
//!
//! Deterministic against a fixed graph. Scores decay monotonically along a
//! path, so ties break on id and the same snapshot always yields the same
//! result.

use std::collections::BTreeMap;

use crate::graph::types::{
    EdgeKind, GraphEdge, GraphNode, NodeInterval, is_entity_node,
};
use crate::graph::validity::is_edge_valid_as_of;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraversalOptions {
    /// Worst-case depth ceiling. Not the selector.
    pub max_hops: i64,
    /// How many frontier entries survive each expansion. This is the selector.
    pub beam_width: usize,
    /// Paths decaying below this are abandoned.
    pub min_score: f64,
    /// Hard ceiling on candidates returned, and on nodes expanded along the
    /// way. A beam bounds how far discovery spreads, not how wide a single hop
    /// reaches: one node in a dense graph touches every neighbour it has.
    /// Without this, traversal hands the ranking stage an entire namespace.
    pub max_nodes: usize,
    /// Multiplied in once per hop, on top of edge weight and confidence.
    pub hop_decay: f64,
    pub as_of_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraversalHit {
    pub id: String,
    pub score: f64,
    pub hops: i64,
    /// The edge kind that reached this node on its best path.
    pub via: Option<EdgeKind>,
    /// The node it was reached from, so a path can be replayed.
    pub from: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphView {
    pub nodes: BTreeMap<String, GraphNode>,
    pub adjacency: BTreeMap<String, Vec<GraphEdge>>,
}

#[must_use]
pub fn build_adjacency(edges: &[GraphEdge]) -> BTreeMap<String, Vec<GraphEdge>> {
    let mut out: BTreeMap<String, Vec<GraphEdge>> = BTreeMap::new();
    for edge in edges {
        out.entry(edge.from.clone()).or_default().push(edge.clone());
        if edge.bidirectional {
            out.entry(edge.to.clone()).or_default().push(edge.clone());
        }
    }
    out
}

fn interval_of(view: &GraphView, id: &str) -> NodeInterval {
    let Some(node) = view.nodes.get(id) else {
        return NodeInterval::default();
    };
    NodeInterval {
        valid_at: node.valid_at.clone(),
        invalid_at: node.invalid_at.clone(),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Frontier {
    id: String,
    score: f64,
    hops: i64,
    via: Option<EdgeKind>,
    from: Option<String>,
}

fn by_score_then_id(a: &Frontier, b: &Frontier) -> std::cmp::Ordering {
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| a.id.cmp(&b.id))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Seed {
    pub id: String,
    pub score: f64,
}

/// What the walk refused, and why.
///
/// The traversal drops candidates in three different ways and, from the
/// survivors alone, they are indistinguishable: a walk that ended at hop two
/// looks the same whether the score floor culled the chain, the beam evicted
/// it, or the graph simply ran out of edges. A caller diagnosing a thin recall
/// needs to tell those apart, so the walk records them as it goes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TraversalTelemetry {
    /// Candidates rejected for scoring below `min_score`, per hop.
    pub culled_by_score: Vec<usize>,
    /// Candidates dropped by the beam when the frontier was cut, per hop.
    pub evicted_by_beam: Vec<usize>,
    /// Frontier entries never expanded because the visit budget ran out.
    pub skipped_by_max_nodes: usize,
    /// Entries the returned list lost to the `max_nodes` cap.
    pub capped_by_max_nodes: usize,
    /// Deepest hop the walk actually reached.
    pub deepest_hop: i64,
    /// True when a hop ended with an empty frontier rather than on a ceiling.
    pub exhausted: bool,
}

#[must_use]
pub fn empty_telemetry() -> TraversalTelemetry {
    TraversalTelemetry::default()
}

#[must_use]
pub fn traverse(
    view: &GraphView,
    seeds: &[Seed],
    opts: &TraversalOptions,
    mut telemetry: Option<&mut TraversalTelemetry>,
) -> Vec<TraversalHit> {
    let mut best: BTreeMap<String, Frontier> = BTreeMap::new();
    for seed in seeds {
        let prior = best.get(&seed.id);
        if prior.is_none_or(|prior| prior.score < seed.score) {
            best.insert(
                seed.id.clone(),
                Frontier {
                    id: seed.id.clone(),
                    score: seed.score,
                    hops: 0,
                    via: None,
                    from: None,
                },
            );
        }
    }

    let mut frontier: Vec<Frontier> = best.values().cloned().collect();
    frontier.sort_by(by_score_then_id);
    let mut visited = 0usize;

    let mut hop: i64 = 0;
    while hop < opts.max_hops && !frontier.is_empty() {
        let mut next: Vec<Frontier> = Vec::new();
        let mut culled = 0usize;

        for (position, current) in frontier.iter().enumerate() {
            if visited >= opts.max_nodes {
                if let Some(telemetry) = telemetry.as_mut() {
                    telemetry.skipped_by_max_nodes += frontier.len() - position;
                }
                break;
            }
            visited += 1;

            for edge in view
                .adjacency
                .get(&current.id)
                .map_or(&[][..], Vec::as_slice)
            {
                let other = if edge.from == current.id {
                    &edge.to
                } else {
                    &edge.from
                };
                if *other == current.id {
                    continue;
                }
                if !is_edge_valid_as_of(
                    edge,
                    &interval_of(view, &edge.from),
                    &interval_of(view, &edge.to),
                    opts.as_of_ms,
                ) {
                    continue;
                }
                let score =
                    current.score * edge.weight_of() * edge.confidence * opts.hop_decay;
                // `!(score >= min_score)` culls a non-finite score; `score < min_score` would let NaN through.
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                let below_floor = !(score >= opts.min_score);
                if below_floor {
                    culled += 1;
                    continue;
                }

                let prior = best.get(other);
                // A node already reached at least this well is not re-expanded;
                // scores only decay along a path, so a later arrival can never
                // improve on it.
                if prior.is_some_and(|prior| prior.score >= score) {
                    continue;
                }

                let reached = Frontier {
                    id: other.clone(),
                    score,
                    hops: current.hops + 1,
                    via: Some(edge.kind),
                    from: Some(current.id.clone()),
                };
                best.insert(other.clone(), reached.clone());
                next.push(reached);
            }
        }

        next.sort_by(by_score_then_id);
        let sorted_len = next.len();
        next.truncate(opts.beam_width);
        frontier = next;
        if let Some(telemetry) = telemetry.as_mut() {
            while telemetry.culled_by_score.len() < hop as usize {
                telemetry.culled_by_score.push(0);
            }
            telemetry.culled_by_score.push(culled);
            while telemetry.evicted_by_beam.len() < hop as usize {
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

    let seed_ids: Vec<&str> = seeds.iter().map(|seed| seed.id.as_str()).collect();
    let mut hits: Vec<Frontier> = best
        .values()
        .filter(|frontier| !is_entity_node(&frontier.id))
        .filter(|frontier| !seed_ids.contains(&frontier.id.as_str()) || frontier.hops == 0)
        .cloned()
        .collect();
    hits.sort_by(by_score_then_id);

    // Seeds are never dropped by the ceiling: they outrank anything the walk
    // found, and losing one would make expansion able to shrink the result.
    let mut capped = 0usize;
    let mut kept: Vec<TraversalHit> = Vec::with_capacity(hits.len());
    for (index, frontier) in hits.into_iter().enumerate() {
        let keep = index < opts.max_nodes || frontier.hops == 0;
        if !keep {
            capped += 1;
            continue;
        }
        kept.push(TraversalHit {
            id: frontier.id,
            score: frontier.score,
            hops: frontier.hops,
            via: frontier.via,
            from: frontier.from,
        });
    }
    if let Some(telemetry) = telemetry.as_mut() {
        telemetry.capped_by_max_nodes += capped;
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::types::{GraphNode, NodeKind, edge_weight, entity_node_id};

    const NOW: f64 = 1_780_272_000_000.0; // 2026-06-01T00:00:00Z

    fn opts() -> TraversalOptions {
        TraversalOptions {
            max_hops: 4,
            beam_width: 8,
            min_score: 0.01,
            max_nodes: 1000,
            hop_decay: 0.8,
            as_of_ms: NOW,
        }
    }

    fn node(id: &str) -> GraphNode {
        GraphNode {
            id: id.to_owned(),
            kind: NodeKind::Memory,
            namespace: "team".to_owned(),
            valid_at: None,
            invalid_at: None,
            importance: 0.4,
            subtype: None,
        }
    }

    fn entity(id: &str) -> GraphNode {
        GraphNode {
            kind: NodeKind::Entity,
            ..node(id)
        }
    }

    fn edge(from: &str, to: &str) -> GraphEdge {
        GraphEdge::new(from, to, EdgeKind::Supports)
    }

    fn view(nodes: &[GraphNode], edges: &[GraphEdge]) -> GraphView {
        GraphView {
            nodes: nodes
                .iter()
                .map(|node| (node.id.clone(), node.clone()))
                .collect(),
            adjacency: build_adjacency(edges),
        }
    }

    fn chain(length: usize) -> (GraphView, Vec<String>) {
        let ids: Vec<String> = (0..length).map(|index| format!("n{index:02}")).collect();
        let edges: Vec<GraphEdge> = ids
            .windows(2)
            .map(|pair| edge(&pair[0], &pair[1]))
            .collect();
        let nodes: Vec<GraphNode> = ids.iter().map(|id| node(id)).collect();
        (view(&nodes, &edges), ids)
    }

    fn seed(id: &str, score: f64) -> Seed {
        Seed {
            id: id.to_owned(),
            score,
        }
    }

    #[test]
    fn a_neighbour_of_a_seed_is_reached_and_the_seed_keeps_its_own_score() {
        let v = view(&[node("a"), node("b")], &[edge("a", "b")]);
        let hits = traverse(&v, &[seed("a", 1.0)], &opts(), None);
        assert_eq!(hits[0].id, "a");
        assert_eq!(hits[0].score, 1.0);
        assert_eq!(hits[0].hops, 0);
        let b = match hits.iter().find(|hit| hit.id == "b") {
            Some(b) => b,
            None => panic!("the neighbour was never reached"),
        };
        assert_eq!(b.hops, 1);
        assert_eq!(b.via, Some(EdgeKind::Supports));
    }

    #[test]
    fn relevance_decays_with_every_hop() {
        let (v, ids) = chain(5);
        let hits = traverse(&v, &[seed(&ids[0], 1.0)], &opts(), None);
        let by_id: BTreeMap<&str, &TraversalHit> =
            hits.iter().map(|hit| (hit.id.as_str(), hit)).collect();
        for index in 1..4 {
            let (Some(near), Some(far)) = (
                by_id.get(ids[index].as_str()),
                by_id.get(ids[index + 1].as_str()),
            ) else {
                panic!("chain broke at {index}");
            };
            assert!(far.score < near.score, "hop {} did not decay", index + 1);
        }
    }

    #[test]
    fn a_stronger_edge_kind_beats_a_weaker_one_at_the_same_depth() {
        let v = view(
            &[node("seed"), node("strong"), node("weak")],
            &[
                GraphEdge::new("seed", "strong", EdgeKind::Corrects),
                GraphEdge::new("seed", "weak", EdgeKind::CoOccurs),
            ],
        );
        let hits = traverse(&v, &[seed("seed", 1.0)], &opts(), None);
        let strong = hits
            .iter()
            .find(|hit| hit.id == "strong")
            .map(|hit| hit.score);
        let weak = hits
            .iter()
            .find(|hit| hit.id == "weak")
            .map(|hit| hit.score);
        assert!(strong.unwrap_or(0.0) > weak.unwrap_or(0.0));
    }

    #[test]
    fn edge_confidence_separates_two_edges_of_the_same_kind() {
        let v = view(
            &[node("seed"), node("sure"), node("unsure")],
            &[
                edge("seed", "sure").confident(1.0),
                edge("seed", "unsure").confident(0.2),
            ],
        );
        let hits = traverse(&v, &[seed("seed", 1.0)], &opts(), None);
        let sure = hits
            .iter()
            .find(|hit| hit.id == "sure")
            .map(|hit| hit.score);
        let unsure = hits
            .iter()
            .find(|hit| hit.id == "unsure")
            .map(|hit| hit.score);
        assert!(sure.unwrap_or(0.0) > unsure.unwrap_or(0.0));
    }

    #[test]
    fn max_hops_bounds_depth_and_nothing_beyond_it_is_reached() {
        let (v, ids) = chain(8);
        let shallow = traverse(
            &v,
            &[seed(&ids[0], 1.0)],
            &TraversalOptions {
                max_hops: 2,
                ..opts()
            },
            None,
        );
        assert!(shallow.iter().all(|hit| hit.hops <= 2));
        assert!(!shallow.iter().any(|hit| hit.id == ids[3]));

        let deep = traverse(
            &v,
            &[seed(&ids[0], 1.0)],
            &TraversalOptions {
                max_hops: 6,
                min_score: 0.0,
                ..opts()
            },
            None,
        );
        assert!(
            deep.iter().any(|hit| hit.id == ids[6]),
            "a deeper ceiling must reach further"
        );
    }

    #[test]
    fn max_hops_zero_disables_expansion_and_returns_only_seeds() {
        let (v, ids) = chain(4);
        let hits = traverse(
            &v,
            &[seed(&ids[0], 1.0)],
            &TraversalOptions {
                max_hops: 0,
                ..opts()
            },
            None,
        );
        assert_eq!(
            hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>(),
            vec![ids[0].clone()]
        );
    }

    #[test]
    fn the_beam_is_the_selector_widening_it_reaches_further_than_deepening_does() {
        let spokes: Vec<String> = (0..24).map(|index| format!("s{index:02}")).collect();
        let mut nodes = vec![node("hub")];
        nodes.extend(spokes.iter().map(|id| node(id)));
        nodes.extend(spokes.iter().map(|id| node(&format!("{id}-leaf"))));
        let mut edges: Vec<GraphEdge> = Vec::new();
        for (index, id) in spokes.iter().enumerate() {
            edges.push(edge("hub", id).confident(1.0 - index as f64 * 0.01));
            edges.push(edge(id, &format!("{id}-leaf")));
        }
        let v = view(&nodes, &edges);
        let leaves =
            |hits: &[TraversalHit]| hits.iter().filter(|hit| hit.id.ends_with("-leaf")).count();

        let narrow_deep = traverse(
            &v,
            &[seed("hub", 1.0)],
            &TraversalOptions {
                beam_width: 3,
                max_hops: 10,
                min_score: 0.0,
                ..opts()
            },
            None,
        );
        let wide_shallow = traverse(
            &v,
            &[seed("hub", 1.0)],
            &TraversalOptions {
                beam_width: 24,
                max_hops: 2,
                min_score: 0.0,
                ..opts()
            },
            None,
        );

        assert_eq!(
            leaves(&narrow_deep),
            3,
            "a beam of three walked through more than three spokes"
        );
        assert_eq!(leaves(&wide_shallow), 24);
        assert!(leaves(&wide_shallow) > leaves(&narrow_deep));
    }

    #[test]
    fn a_beam_of_one_still_admits_every_neighbour_of_a_seed() {
        let spokes: Vec<String> = (0..6).map(|index| format!("s{index}")).collect();
        let mut nodes = vec![node("hub")];
        nodes.extend(spokes.iter().map(|id| node(id)));
        let edges: Vec<GraphEdge> = spokes.iter().map(|id| edge("hub", id)).collect();
        let hits = traverse(
            &view(&nodes, &edges),
            &[seed("hub", 1.0)],
            &TraversalOptions {
                beam_width: 1,
                max_hops: 1,
                ..opts()
            },
            None,
        );
        assert_eq!(hits.len(), spokes.len() + 1);
    }

    #[test]
    fn the_score_floor_abandons_a_decayed_path() {
        let (v, ids) = chain(10);
        let hits = traverse(
            &v,
            &[seed(&ids[0], 1.0)],
            &TraversalOptions {
                max_hops: 10,
                min_score: 0.4,
                ..opts()
            },
            None,
        );
        assert!(
            hits.iter().all(|hit| hit.score >= 0.4),
            "a hit survived below the floor"
        );
        assert!(hits.len() < ids.len(), "the floor pruned nothing");
    }

    #[test]
    fn an_edge_invalid_at_the_queried_instant_is_not_walked() {
        let v = view(
            &[node("a"), node("b")],
            &[GraphEdge::new("a", "b", EdgeKind::About).between(
                Some("2020-01-01T00:00:00.000Z".to_owned()),
                Some("2023-01-01T00:00:00.000Z".to_owned()),
            )],
        );
        let during = traverse(
            &v,
            &[seed("a", 1.0)],
            &TraversalOptions {
                as_of_ms: 1_622_505_600_000.0, // 2021-06-01
                ..opts()
            },
            None,
        );
        assert!(during.iter().any(|hit| hit.id == "b"), "the edge was live");

        let after = traverse(&v, &[seed("a", 1.0)], &opts(), None);
        assert!(
            !after.iter().any(|hit| hit.id == "b"),
            "an ended relationship was walked"
        );
    }

    #[test]
    fn entity_nodes_join_memories_without_appearing_as_results() {
        let acme = entity_node_id("acme", None);
        let v = view(
            &[node("m1"), node("m2"), entity(&acme)],
            &[
                GraphEdge::new("m1", &acme, EdgeKind::About),
                GraphEdge::new("m2", &acme, EdgeKind::About),
            ],
        );
        let hits = traverse(&v, &[seed("m1", 1.0)], &opts(), None);
        assert!(
            !hits.iter().any(|hit| hit.id == acme),
            "an entity node leaked into results"
        );
        assert!(
            hits.iter().any(|hit| hit.id == "m2"),
            "the entity did not join the memories"
        );
    }

    #[test]
    fn the_node_ceiling_bounds_work_on_a_dense_graph() {
        let ids: Vec<String> = (0..40).map(|index| format!("d{index:02}")).collect();
        let mut edges: Vec<GraphEdge> = Vec::new();
        for (index, a) in ids.iter().enumerate() {
            for b in ids.iter().skip(index + 1) {
                edges.push(edge(a, b));
            }
        }
        let nodes: Vec<GraphNode> = ids.iter().map(|id| node(id)).collect();
        let hits = traverse(
            &view(&nodes, &edges),
            &[seed(&ids[0], 1.0)],
            &TraversalOptions {
                max_hops: 10,
                beam_width: 64,
                min_score: 0.0,
                max_nodes: 5,
                ..opts()
            },
            None,
        );
        assert!(
            hits.len() < ids.len(),
            "visited {} of {} despite the ceiling",
            hits.len(),
            ids.len()
        );
    }

    #[test]
    fn traversal_is_deterministic_against_a_fixed_graph() {
        let (v, ids) = chain(9);
        let a = traverse(&v, &[seed(&ids[0], 1.0)], &opts(), None);
        assert_eq!(a, traverse(&v, &[seed(&ids[0], 1.0)], &opts(), None));
    }

    #[test]
    fn edge_insertion_order_does_not_change_the_result() {
        let nodes = vec![node("a"), node("b"), node("c")];
        let edges = vec![
            edge("a", "b"),
            edge("b", "c"),
            GraphEdge::new("a", "c", EdgeKind::CoOccurs),
        ];
        let forward = traverse(&view(&nodes, &edges), &[seed("a", 1.0)], &opts(), None);
        let mut reversed = edges.clone();
        reversed.reverse();
        let backward = traverse(&view(&nodes, &reversed), &[seed("a", 1.0)], &opts(), None);
        assert_eq!(forward, backward);
    }

    #[test]
    fn a_directed_edge_is_not_walked_backwards_unless_it_says_it_is() {
        let v = view(&[node("a"), node("b")], &[edge("a", "b").one_way()]);
        assert_eq!(traverse(&v, &[seed("b", 1.0)], &opts(), None).len(), 1);
        assert!(traverse(&v, &[seed("a", 1.0)], &opts(), None).len() > 1);
    }

    #[test]
    fn a_cycle_terminates_rather_than_looping() {
        let v = view(
            &[node("a"), node("b"), node("c")],
            &[edge("a", "b"), edge("b", "c"), edge("c", "a")],
        );
        let hits = traverse(
            &v,
            &[seed("a", 1.0)],
            &TraversalOptions {
                max_hops: 12,
                min_score: 0.0,
                ..opts()
            },
            None,
        );
        assert_eq!(hits.len(), 3);
        let unique: std::collections::BTreeSet<&str> =
            hits.iter().map(|hit| hit.id.as_str()).collect();
        assert_eq!(unique.len(), 3, "a node was emitted twice");
    }

    #[test]
    fn an_empty_seed_set_traverses_nothing() {
        let (v, _) = chain(4);
        assert!(traverse(&v, &[], &opts(), None).is_empty());
    }

    #[test]
    fn a_seed_with_no_edges_is_returned_alone() {
        let v = view(&[node("lonely")], &[]);
        assert_eq!(
            traverse(&v, &[seed("lonely", 0.5)], &opts(), None),
            [TraversalHit {
                id: "lonely".to_owned(),
                score: 0.5,
                hops: 0,
                via: None,
                from: None,
            }]
        );
    }

    #[test]
    fn telemetry_tells_a_score_floor_cull_from_a_beam_eviction() {
        let mut nodes = vec![node("seed")];
        let mut edges: Vec<GraphEdge> = Vec::new();
        for index in 0..6 {
            nodes.push(node(&format!("strong-{index}")));
            edges.push(
                GraphEdge::new("seed", format!("strong-{index}"), EdgeKind::Corrects).one_way(),
            );
            nodes.push(node(&format!("weak-{index}")));
            edges.push(
                GraphEdge::new("seed", format!("weak-{index}"), EdgeKind::CoOccurs).one_way(),
            );
        }
        let v = view(&nodes, &edges);

        let mut telemetry = empty_telemetry();
        let _ = traverse(
            &v,
            &[seed("seed", 1.0)],
            &TraversalOptions {
                max_hops: 2,
                beam_width: 2,
                max_nodes: 100,
                min_score: 0.5,
                hop_decay: 1.0,
                as_of_ms: NOW,
            },
            Some(&mut telemetry),
        );

        // co_occurs weighs 0.35, below the 0.5 floor; corrects weighs 0.9,
        // above it.
        assert_eq!(
            telemetry.culled_by_score[0], 6,
            "weak edges were not recorded as floor culls"
        );
        assert_eq!(
            telemetry.evicted_by_beam[0], 4,
            "beam eviction was not recorded"
        );
        assert_ne!(telemetry.culled_by_score[0], telemetry.evicted_by_beam[0]);
    }

    #[test]
    fn telemetry_separates_an_exhausted_visit_budget_from_a_spent_hop_limit() {
        let mut nodes: Vec<GraphNode> = (0..8).map(|index| node(&format!("s{index}"))).collect();
        nodes.push(node("target"));
        let edges: Vec<GraphEdge> = (0..8)
            .map(|index| {
                GraphEdge::new(format!("s{index}"), "target", EdgeKind::Corrects).one_way()
            })
            .collect();
        let v = view(&nodes, &edges);

        let mut telemetry = empty_telemetry();
        let seeds: Vec<Seed> = (0..8)
            .map(|index| seed(&format!("s{index}"), 1.0))
            .collect();
        let _ = traverse(
            &v,
            &seeds,
            &TraversalOptions {
                max_hops: 3,
                beam_width: 16,
                max_nodes: 2,
                min_score: 0.01,
                hop_decay: 1.0,
                as_of_ms: NOW,
            },
            Some(&mut telemetry),
        );

        assert!(
            telemetry.skipped_by_max_nodes > 0,
            "the visit budget ran out unnoticed"
        );
        assert!(
            telemetry.deepest_hop < 3,
            "the hop limit was not the binding constraint"
        );
    }

    #[test]
    fn a_walk_that_ran_out_of_edges_reports_exhaustion_not_a_cull() {
        let v = view(&[node("lonely")], &[]);
        let mut telemetry = empty_telemetry();
        let _ = traverse(
            &v,
            &[seed("lonely", 1.0)],
            &TraversalOptions {
                max_hops: 3,
                beam_width: 8,
                max_nodes: 100,
                min_score: 0.01,
                hop_decay: 1.0,
                as_of_ms: NOW,
            },
            Some(&mut telemetry),
        );
        assert!(telemetry.exhausted);
        assert_eq!(telemetry.culled_by_score.first().copied().unwrap_or(0), 0);
        assert_eq!(telemetry.skipped_by_max_nodes, 0);
    }

    #[test]
    fn omitting_the_sink_leaves_traversal_behaviour_unchanged() {
        let v = view(&[node("a"), node("b")], &[edge("a", "b").one_way()]);
        let without = traverse(&v, &[seed("a", 1.0)], &opts(), None);
        let mut telemetry = empty_telemetry();
        let with = traverse(&v, &[seed("a", 1.0)], &opts(), Some(&mut telemetry));
        assert_eq!(without, with);
    }

    fn through_a_relation(weight: Option<f64>) -> f64 {
        let def = weight.map(|weight| crate::graph::types::RelationDef {
            weight,
            timeless: true,
        });
        let v = view(
            &[node("m1"), entity("e1"), entity("e2"), node("m2")],
            &[
                GraphEdge::new("m1", "e1", EdgeKind::About),
                GraphEdge::relation("e1", "e2", "depends_on", "m1", def.as_ref()),
                GraphEdge::new("m2", "e2", EdgeKind::About),
            ],
        );
        let hits = traverse(&v, &[seed("m1", 1.0)], &opts(), None);
        match hits.iter().find(|hit| hit.id == "m2") {
            Some(hit) => hit.score,
            None => panic!("the far memory was never reached"),
        }
    }

    #[test]
    fn a_stamped_relation_weighs_the_hop_and_an_unstamped_one_falls_back() {
        let hop = |weight: f64| weight * 0.8;
        let about = 0.7 * 0.8;
        let expected = |weight: f64| 1.0 * about * hop(weight) * about;
        assert!((through_a_relation(Some(0.9)) - expected(0.9)).abs() < 1e-12);
        assert!((through_a_relation(Some(0.2)) - expected(0.2)).abs() < 1e-12);
        assert!(
            (through_a_relation(None) - expected(edge_weight(EdgeKind::Relation))).abs() < 1e-12
        );
        assert!(through_a_relation(Some(0.9)) > through_a_relation(None));
    }
}
