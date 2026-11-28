//! Best-first traversal over a memory graph, as of an instant.
//!
//! The walk itself lives in `bfm-beam`; this adapter supplies edge validity,
//! weights and the entity-node filter.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::core::graph::types::{
    Edge, GraphEdge, GraphNode, Node, NodeInterval, NodeKind, SUPERSEDES,
};
use crate::core::graph::validity::is_edge_valid_as_of;
use crate::core::temporal::{
    effective_invalid_at, effective_valid_at, is_current, is_interval_valid_as_of,
};
use crate::core::types::MemoryFrontmatter;

pub type Seed = crate::beam::Seed<String>;
pub type TraversalTelemetry = crate::beam::Telemetry;
pub use crate::beam::{Cancelled, NoPath, WalkSummary};

/// Which direction stored edges are walked in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Outgoing,
    Incoming,
    Both,
}

/// Which edge types a walk may follow and what each is worth.
///
/// A type is matched by an edge's relation label when it has one, and by its
/// kind otherwise (the same rule PageRank weights use).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeRules {
    /// Only these types are followed. `None` follows every type.
    pub types: Option<BTreeSet<String>>,
    /// Weight per type, replacing the edge's own weight. A type left out keeps
    /// the edge's own. A weight of 0 takes the type out of the walk.
    pub weights: BTreeMap<String, f64>,
}

impl EdgeRules {
    fn type_of(edge: &GraphEdge) -> [Option<&str>; 2] {
        [edge.label.as_deref(), Some(edge.kind.as_str())]
    }

    #[must_use]
    pub fn admits(&self, edge: &GraphEdge) -> bool {
        self.types.as_ref().is_none_or(|types| {
            Self::type_of(edge)
                .into_iter()
                .flatten()
                .any(|t| types.contains(t))
        })
    }

    #[must_use]
    pub fn weight_of(&self, edge: &GraphEdge) -> f64 {
        Self::type_of(edge)
            .into_iter()
            .flatten()
            .find_map(|t| self.weights.get(t))
            .copied()
            .unwrap_or_else(|| edge.weight_of())
    }
}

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
    rules: &'a EdgeRules,
}

impl crate::beam::Graph for AsOf<'_> {
    type Id = String;
    type Label = String;

    fn edges(&self, from: &String, out: &mut Vec<crate::beam::Edge<String, String>>) {
        for edge in self.view.adjacency.get(from).map_or(&[][..], Vec::as_slice) {
            if !self.rules.admits(edge)
                || !is_edge_valid_as_of(
                    edge,
                    &interval_of(self.view, &edge.from),
                    &interval_of(self.view, &edge.to),
                    self.as_of_ms,
                )
            {
                continue;
            }
            let to = if edge.from == *from {
                &edge.to
            } else {
                &edge.from
            };
            let weight = self.rules.weight_of(edge) * edge.confidence;
            if !(weight.is_finite() && weight > 0.0) {
                continue;
            }
            out.push(crate::beam::Edge {
                to: to.clone(),
                weight,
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
    traverse_with(view, seeds, opts, &EdgeRules::default(), telemetry, &|| {
        false
    })
    .unwrap_or_default()
}

/// [`traverse`] over the edge types `rules` allow, weighted as `rules` say,
/// polling `cancel` before each node is expanded.
///
/// # Errors
///
/// [`Cancelled`] when `cancel` answered true.
pub fn traverse_with(
    view: &GraphView,
    seeds: &[Seed],
    opts: &TraversalOptions,
    rules: &EdgeRules,
    telemetry: Option<&mut TraversalTelemetry>,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<TraversalHit>, Cancelled> {
    traverse_bounded(view, seeds, opts, rules, None, telemetry, cancel).map(|(hits, _)| hits)
}

/// [`traverse_with`] with an optional `max_edges` cap on edges examined across
/// the entire walk.
///
/// # Errors
///
/// [`Cancelled`] when `cancel` answered true.
pub fn traverse_bounded(
    view: &GraphView,
    seeds: &[Seed],
    opts: &TraversalOptions,
    rules: &EdgeRules,
    max_edges: Option<usize>,
    telemetry: Option<&mut TraversalTelemetry>,
    cancel: &dyn Fn() -> bool,
) -> Result<(Vec<TraversalHit>, WalkSummary), Cancelled> {
    let g = AsOf {
        view,
        as_of_ms: opts.as_of_ms,
        rules,
    };
    let beam = crate::beam::Options {
        max_hops: usize::try_from(opts.max_hops).unwrap_or(0),
        beam_width: opts.beam_width,
        min_score: opts.min_score,
        max_nodes: opts.max_nodes,
        hop_decay: opts.hop_decay,
    };
    let (hits, summary) =
        crate::beam::search_bounded(&g, seeds, &beam, max_edges, telemetry, cancel)?;
    let hits = hits
        .into_iter()
        .map(|h| TraversalHit {
            id: h.id,
            score: h.score,
            hops: i64::try_from(h.hops).unwrap_or(i64::MAX),
            via: h.via,
            from: h.from,
        })
        .collect();
    Ok((hits, summary))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathOptions {
    /// Longest path considered, in edges.
    pub max_hops: usize,
    /// Nodes settled before the search gives up.
    pub max_nodes: usize,
    /// Edges examined before the search gives up.
    pub max_edges: usize,
    pub as_of_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphPath {
    /// The nodes from the start to the target, both included.
    pub nodes: Vec<String>,
    /// The type of the edge taken into each node after the first.
    pub via: Vec<String>,
    /// The product of the edge weights along the path.
    pub score: f64,
}

/// The path with the fewest edges from `from` to `to`, the strongest of them
/// when several tie, over the edges valid at `opts.as_of_ms`.
///
/// # Errors
///
/// [`NoPath`] says why there is none.
pub fn shortest_path(
    view: &GraphView,
    from: &str,
    to: &str,
    opts: &PathOptions,
    rules: &EdgeRules,
    cancel: &dyn Fn() -> bool,
) -> Result<GraphPath, NoPath> {
    if cancel() {
        return Err(NoPath::Cancelled);
    }
    if !view.nodes.contains_key(from) || !view.nodes.contains_key(to) {
        return Err(NoPath::Unreachable);
    }
    let g = AsOf {
        view,
        as_of_ms: opts.as_of_ms,
        rules,
    };
    let limits = crate::beam::PathLimits {
        max_hops: opts.max_hops,
        max_nodes: opts.max_nodes,
        max_edges: opts.max_edges,
    };
    let path = crate::beam::shortest_path(&g, &from.to_owned(), &to.to_owned(), &limits, cancel)?;
    Ok(GraphPath {
        nodes: path.nodes,
        via: path.labels,
        score: path.score,
    })
}

/// Options controlling how a stored `(nodes, edges)` snapshot is projected into
/// a [`GraphView`] at `as_of_ms`.
#[derive(Clone, Debug)]
pub struct ViewOptions<'a> {
    pub as_of_ms: f64,
    pub rules: &'a EdgeRules,
    pub direction: Direction,
    pub default_weights: Option<&'a BTreeMap<String, f64>>,
    pub timeless_kinds: Option<&'a BTreeSet<String>>,
}

/// The view a stored graph presents as of an instant: nodes outside their
/// validity window are gone, and so is every edge that is not valid then, that
/// is not an allowed type, or that lost an end. Stored edges are directed.
///
/// Every node is walkable and returnable; a stored node has no entity role.
#[must_use]
pub fn view_as_of(nodes: &[Node], edges: &[Edge], as_of_ms: f64, rules: &EdgeRules) -> GraphView {
    let opts = ViewOptions {
        as_of_ms,
        rules,
        direction: Direction::Outgoing,
        default_weights: None,
        timeless_kinds: None,
    };
    view_as_of_with(nodes, edges, &opts, &|| false).unwrap_or_default()
}

fn node_valid_and_interval(node: &Node, as_of_ms: f64) -> Option<NodeInterval> {
    if node.content.is_some() {
        let mut fm = MemoryFrontmatter::from_entries(node.properties.clone());
        if let Some(v) = &node.valid_at {
            fm.set("valid_at", v.clone());
        }
        if let Some(v) = &node.invalid_at {
            fm.set("invalid_at", v.clone());
        }
        if !is_current(&fm, as_of_ms) {
            return None;
        }
        return Some(NodeInterval {
            valid_at: effective_valid_at(&fm).map(str::to_owned),
            invalid_at: effective_invalid_at(&fm).map(str::to_owned),
        });
    }
    if !is_interval_valid_as_of(
        node.valid_at.as_deref(),
        node.invalid_at.as_deref(),
        as_of_ms,
    ) {
        return None;
    }
    Some(NodeInterval {
        valid_at: node.valid_at.clone(),
        invalid_at: node.invalid_at.clone(),
    })
}

/// [`view_as_of`] with direction, ontology defaults, and cooperative cancellation.
///
/// # Errors
///
/// [`Cancelled`] when `cancel` answered true while building the view.
pub fn view_as_of_with(
    nodes: &[Node],
    edges: &[Edge],
    opts: &ViewOptions<'_>,
    cancel: &dyn Fn() -> bool,
) -> Result<GraphView, Cancelled> {
    let mut intervals: BTreeMap<&str, NodeInterval> = BTreeMap::new();
    let mut kept: BTreeMap<String, GraphNode> = BTreeMap::new();
    for (idx, n) in nodes.iter().enumerate() {
        if idx.is_multiple_of(1024) && cancel() {
            return Err(Cancelled);
        }
        let Some(interval) = node_valid_and_interval(n, opts.as_of_ms) else {
            continue;
        };
        intervals.insert(n.id.as_str(), interval.clone());
        kept.insert(
            n.id.clone(),
            GraphNode {
                id: n.id.clone(),
                kind: NodeKind::Memory,
                namespace: String::new(),
                valid_at: interval.valid_at,
                invalid_at: interval.invalid_at,
                importance: 0.0,
                subtype: Some(n.kind.clone()),
            },
        );
    }

    let mut live: Vec<GraphEdge> = Vec::new();
    for (idx, e) in edges.iter().enumerate() {
        if idx.is_multiple_of(1024) && cancel() {
            return Err(Cancelled);
        }
        if !kept.contains_key(&e.from) || !kept.contains_key(&e.to) {
            continue;
        }
        let label = e
            .properties
            .get("label")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let confidence = e
            .properties
            .get("confidence")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .unwrap_or(1.0);
        let weight = e
            .properties
            .get("weight")
            .and_then(Value::as_f64)
            .filter(|w| w.is_finite() && *w >= 0.0)
            .or_else(|| {
                let weights = opts.default_weights?;
                label
                    .as_deref()
                    .and_then(|l| weights.get(l))
                    .or_else(|| weights.get(&e.kind))
                    .copied()
            })
            .unwrap_or(1.0);
        let timeless = e
            .properties
            .get("timeless")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                e.kind == SUPERSEDES
                    || opts.timeless_kinds.is_some_and(|kinds| {
                        label.as_deref().is_some_and(|l| kinds.contains(l))
                            || kinds.contains(&e.kind)
                    })
            });
        let (from, to, bidirectional) = match opts.direction {
            Direction::Outgoing => (
                e.from.clone(),
                e.to.clone(),
                e.properties
                    .get("bidirectional")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            Direction::Incoming => (e.to.clone(), e.from.clone(), false),
            Direction::Both => (e.from.clone(), e.to.clone(), true),
        };
        let mut edge = GraphEdge::new(from, to, &e.kind)
            .confident(confidence)
            .between(e.valid_at.clone(), e.invalid_at.clone());
        edge.bidirectional = bidirectional;
        edge.label = label;
        edge.weight = Some(weight);
        edge.timeless = Some(timeless);

        if !opts.rules.admits(&edge) {
            continue;
        }
        let end = |id: &str| intervals.get(id).cloned().unwrap_or_default();
        if !is_edge_valid_as_of(&edge, &end(&edge.from), &end(&edge.to), opts.as_of_ms) {
            continue;
        }
        live.push(edge);
    }

    Ok(GraphView {
        nodes: kept,
        adjacency: build_adjacency(&live),
        thread_kind: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::graph::types::{GraphNode, NodeKind, entity_node_id};
    use crate::core::vocab::{defaults, extended};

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

    fn stored(id: &str) -> Node {
        Node {
            id: id.to_owned(),
            kind: "note".to_owned(),
            ..Node::default()
        }
    }

    fn stored_edge(from: &str, to: &str, kind: &str) -> Edge {
        Edge {
            id: format!("{from}-{kind}-{to}"),
            kind: kind.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            ..Edge::default()
        }
    }

    fn rules(types: &[&str], weights: &[(&str, f64)]) -> EdgeRules {
        EdgeRules {
            types: (!types.is_empty()).then(|| types.iter().map(|t| (*t).to_owned()).collect()),
            weights: weights.iter().map(|(k, w)| ((*k).to_owned(), *w)).collect(),
        }
    }

    fn reach(hits: &[TraversalHit], id: &str) -> Option<f64> {
        hits.iter().find(|h| h.id == id).map(|h| h.score)
    }

    #[test]
    fn an_edge_type_filter_walks_only_the_listed_types() {
        let nodes = [stored("a"), stored("b"), stored("c")];
        let edges = [
            stored_edge("a", "b", "knows"),
            stored_edge("a", "c", "owns"),
        ];
        let only = rules(&["knows"], &[]);
        let v = view_as_of(&nodes, &edges, NOW, &only);
        let hits = traverse_with(&v, &[seed("a", 1.0)], &opts(), &only, None, &|| false)
            .unwrap_or_default();
        assert!(reach(&hits, "b").is_some());
        assert!(reach(&hits, "c").is_none());
    }

    #[test]
    fn per_type_weights_reorder_what_the_walk_finds() {
        let nodes = [stored("a"), stored("b"), stored("c")];
        let edges = [
            stored_edge("a", "b", "knows"),
            stored_edge("a", "c", "owns"),
        ];
        let v = view_as_of(&nodes, &edges, NOW, &EdgeRules::default());
        let run = |r: &EdgeRules| {
            traverse_with(&v, &[seed("a", 1.0)], &opts(), r, None, &|| false).unwrap_or_default()
        };
        let even = run(&EdgeRules::default());
        assert_eq!(reach(&even, "b"), reach(&even, "c"));
        let tilted = run(&rules(&[], &[("owns", 0.2)]));
        assert!(reach(&tilted, "b") > reach(&tilted, "c"));
        let off = run(&rules(&[], &[("owns", 0.0)]));
        assert!(reach(&off, "c").is_none());
    }

    #[test]
    fn a_view_as_of_drops_what_is_not_valid_then() {
        let mut gone = stored("gone");
        gone.invalid_at = Some("2026-01-01T00:00:00.000Z".to_owned());
        let nodes = [stored("a"), stored("b"), gone];
        let mut late = stored_edge("a", "b", "knows");
        late.valid_at = Some("2027-01-01T00:00:00.000Z".to_owned());
        let edges = [late, stored_edge("a", "gone", "knows")];
        let v = view_as_of(&nodes, &edges, NOW, &EdgeRules::default());
        assert!(!v.nodes.contains_key("gone"));
        assert!(v.adjacency.is_empty(), "{:?}", v.adjacency);
        let earlier = view_as_of(&nodes, &edges, NOW - 2e10, &EdgeRules::default());
        assert!(earlier.nodes.contains_key("gone"));
        assert!(earlier.adjacency.contains_key("a"));
    }

    #[test]
    fn stored_edges_are_directed() {
        let nodes = [stored("a"), stored("b")];
        let edges = [stored_edge("a", "b", "knows")];
        let v = view_as_of(&nodes, &edges, NOW, &EdgeRules::default());
        let back = traverse(&v, &[seed("b", 1.0)], &opts(), None);
        assert!(reach(&back, "a").is_none());
    }

    #[test]
    fn a_shortest_path_follows_valid_edges_of_allowed_types() {
        let nodes = [stored("a"), stored("b"), stored("c"), stored("d")];
        let mut stale = stored_edge("a", "d", "knows");
        stale.invalid_at = Some("2026-01-01T00:00:00.000Z".to_owned());
        let edges = [
            stale,
            stored_edge("a", "b", "knows"),
            stored_edge("b", "d", "owns"),
            stored_edge("a", "c", "knows"),
            stored_edge("c", "d", "knows"),
        ];
        let po = PathOptions {
            max_hops: 5,
            max_nodes: 100,
            max_edges: 1000,
            as_of_ms: NOW,
        };
        let all = EdgeRules::default();
        let v = view_as_of(&nodes, &edges, NOW, &all);
        let path = shortest_path(&v, "a", "d", &po, &all, &|| false);
        assert!(path.is_ok_and(|p| p.nodes.len() == 3 && p.via.len() == 2));
        let knows = rules(&["knows"], &[]);
        let v = view_as_of(&nodes, &edges, NOW, &knows);
        let path = shortest_path(&v, "a", "d", &po, &knows, &|| false);
        assert!(path.is_ok_and(|p| p.nodes == ["a", "c", "d"]));
        assert_eq!(
            shortest_path(&v, "d", "a", &po, &knows, &|| false),
            Err(NoPath::Unreachable)
        );
    }

    #[test]
    fn cancellation_stops_a_traversal() {
        let (v, ids) = chain(6);
        let out = traverse_with(
            &v,
            &[seed(&ids[0], 1.0)],
            &opts(),
            &EdgeRules::default(),
            None,
            &|| true,
        );
        assert_eq!(out, Err(Cancelled));
    }

    #[test]
    fn zero_weight_excludes_edge_type_even_when_min_score_is_zero() {
        let nodes = [stored("a"), stored("b"), stored("c")];
        let edges = [
            stored_edge("a", "b", "knows"),
            stored_edge("a", "c", "owns"),
        ];
        let v = view_as_of(&nodes, &edges, NOW, &EdgeRules::default());
        let zero_floor = TraversalOptions {
            min_score: 0.0,
            ..opts()
        };
        let off = rules(&[], &[("owns", 0.0)]);
        let hits = traverse_with(&v, &[seed("a", 1.0)], &zero_floor, &off, None, &|| false)
            .unwrap_or_default();
        assert!(reach(&hits, "b").is_some());
        assert!(reach(&hits, "c").is_none());
    }

    #[test]
    fn direction_and_edge_properties_and_memory_validity_work_in_view_as_of_with() {
        let mut mem_node = stored("mem-1");
        mem_node.content = Some("old fact".to_owned());
        mem_node
            .properties
            .insert("status".to_owned(), Value::String("forgotten".to_owned()));
        let mut active_mem = stored("mem-2");
        active_mem.content = Some("active fact".to_owned());
        active_mem.properties.insert(
            "created".to_owned(),
            Value::String("2026-05-01T00:00:00.000Z".to_owned()),
        );
        let nodes = [stored("a"), stored("b"), mem_node, active_mem];
        let mut rel = stored_edge("a", "b", "relation");
        rel.properties
            .insert("label".to_owned(), Value::String("depends_on".to_owned()));
        rel.properties.insert("weight".to_owned(), Value::from(0.6));
        rel.properties
            .insert("confidence".to_owned(), Value::from(0.5));
        let edges = [rel, stored_edge("mem-1", "a", "about")];

        let only_dep = rules(&["depends_on"], &[]);
        let incoming = ViewOptions {
            as_of_ms: NOW,
            rules: &only_dep,
            direction: Direction::Incoming,
            default_weights: None,
            timeless_kinds: None,
        };
        let v =
            view_as_of_with(&nodes, &edges, &incoming, &|| false).unwrap_or_else(|e| panic!("{e}"));
        assert!(!v.nodes.contains_key("mem-1"));
        assert!(v.nodes.contains_key("mem-2"));
        let hits = traverse_with(&v, &[seed("b", 1.0)], &opts(), &only_dep, None, &|| false)
            .unwrap_or_default();
        let hit_a = reach(&hits, "a").unwrap_or(0.0);
        assert!((hit_a - (0.6 * 0.5 * 0.8)).abs() < 1e-12, "hit_a={hit_a}");
    }

    #[test]
    fn shortest_path_rejects_endpoints_absent_from_view() {
        let nodes = [stored("a")];
        let v = view_as_of(&nodes, &[], NOW, &EdgeRules::default());
        let po = PathOptions {
            max_hops: 4,
            max_nodes: 10,
            max_edges: 100,
            as_of_ms: NOW,
        };
        assert_eq!(
            shortest_path(
                &v,
                "missing",
                "missing",
                &po,
                &EdgeRules::default(),
                &|| false
            ),
            Err(NoPath::Unreachable)
        );
    }
}
