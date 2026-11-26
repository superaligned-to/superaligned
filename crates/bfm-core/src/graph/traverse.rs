//! Best-first traversal over a memory graph, as of an instant.
//!
//! The walk itself lives in `bfm-beam`; this adapter supplies edge validity,
//! weights and the entity-node filter.

use std::collections::BTreeMap;

use crate::graph::types::{GraphEdge, GraphNode, NodeInterval, NodeKind};
use crate::graph::validity::is_edge_valid_as_of;

pub type Seed = bfm_beam::Seed<String>;
pub type TraversalTelemetry = bfm_beam::Telemetry;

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
    pub via: Option<String>,
    /// The node it was reached from, so a path can be replayed.
    pub from: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphView {
    pub nodes: BTreeMap<String, GraphNode>,
    pub adjacency: BTreeMap<String, Vec<GraphEdge>>,
    /// The configured edge kind used to group adjacent turns in recall.
    pub thread_kind: Option<String>,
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

struct AsOf<'a> {
    view: &'a GraphView,
    as_of_ms: f64,
}

impl bfm_beam::Graph for AsOf<'_> {
    type Id = String;
    type Label = String;

    fn edges(&self, from: &String, out: &mut Vec<bfm_beam::Edge<String, String>>) {
        for edge in self.view.adjacency.get(from).map_or(&[][..], Vec::as_slice) {
            if !is_edge_valid_as_of(
                edge,
                &interval_of(self.view, &edge.from),
                &interval_of(self.view, &edge.to),
                self.as_of_ms,
            ) {
                continue;
            }
            let to = if edge.from == *from {
                &edge.to
            } else {
                &edge.from
            };
            out.push(bfm_beam::Edge {
                to: to.clone(),
                weight: edge.weight_of() * edge.confidence,
                label: edge.kind.clone(),
            });
        }
    }

    fn emits(&self, id: &String) -> bool {
        self.view
            .nodes
            .get(id)
            .is_none_or(|node| node.kind != NodeKind::Entity)
    }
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
    telemetry: Option<&mut TraversalTelemetry>,
) -> Vec<TraversalHit> {
    let g = AsOf {
        view,
        as_of_ms: opts.as_of_ms,
    };
    let beam = bfm_beam::Options {
        max_hops: usize::try_from(opts.max_hops).unwrap_or(0),
        beam_width: opts.beam_width,
        min_score: opts.min_score,
        max_nodes: opts.max_nodes,
        hop_decay: opts.hop_decay,
    };
    bfm_beam::search(&g, seeds, &beam, telemetry)
        .into_iter()
        .map(|h| TraversalHit {
            id: h.id,
            score: h.score,
            hops: i64::try_from(h.hops).unwrap_or(i64::MAX),
            via: h.via,
            from: h.from,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::types::{GraphNode, NodeKind, entity_node_id};
    use crate::vocab::{defaults, extended};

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

    fn stamped_edge(from: impl Into<String>, to: impl Into<String>, kind: &str) -> GraphEdge {
        GraphEdge::new(from, to, kind).stamped(&defaults())
    }

    fn edge(from: &str, to: &str) -> GraphEdge {
        stamped_edge(from, to, "supports")
    }

    fn view(nodes: &[GraphNode], edges: &[GraphEdge]) -> GraphView {
        GraphView {
            nodes: nodes
                .iter()
                .map(|node| (node.id.clone(), node.clone()))
                .collect(),
            adjacency: build_adjacency(edges),
            thread_kind: None,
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
        assert_eq!(b.via, Some("supports".to_owned()));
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
                stamped_edge("seed", "strong", "corrects"),
                stamped_edge("seed", "weak", "co_occurs"),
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
            &[stamped_edge("a", "b", "about").between(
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
                stamped_edge("m1", &acme, "about"),
                stamped_edge("m2", &acme, "about"),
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
    fn a_node_is_an_entity_by_its_kind_not_by_its_id() {
        let v = view(
            &[node("m1"), node("entity:m2"), entity("e1")],
            &[
                stamped_edge("m1", "e1", "about"),
                stamped_edge("entity:m2", "e1", "about"),
            ],
        );
        let ids: Vec<String> = traverse(&v, &[seed("m1", 1.0)], &opts(), None)
            .into_iter()
            .map(|hit| hit.id)
            .collect();
        assert_eq!(ids, ["m1", "entity:m2"]);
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
            stamped_edge("a", "c", "co_occurs"),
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
            edges.push(stamped_edge("seed", format!("strong-{index}"), "corrects").one_way());
            nodes.push(node(&format!("weak-{index}")));
            edges.push(stamped_edge("seed", format!("weak-{index}"), "co_occurs").one_way());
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
            .map(|index| stamped_edge(format!("s{index}"), "target", "corrects").one_way())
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
        let vocab = match weight {
            Some(weight) => extended(&[], &[], &[("depends_on", weight, true)]),
            None => defaults(),
        };
        let v = view(
            &[node("m1"), entity("e1"), entity("e2"), node("m2")],
            &[
                stamped_edge("m1", "e1", "about"),
                GraphEdge::relation("e1", "e2", "depends_on", "m1").stamped(&vocab),
                stamped_edge("m2", "e2", "about"),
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
        assert!((through_a_relation(None) - expected(0.5)).abs() < 1e-12);
        assert!(through_a_relation(Some(0.9)) > through_a_relation(None));
    }
}
