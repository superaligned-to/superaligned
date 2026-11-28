use super::*;
use crate::core::graph::traverse::build_adjacency;
use crate::core::graph::types::{GraphNode, NodeKind};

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

fn view<S: AsRef<str>>(ids: &[S], edges: &[GraphEdge]) -> GraphView {
    GraphView {
        nodes: ids
            .iter()
            .map(|id| (id.as_ref().to_owned(), node(id.as_ref())))
            .collect(),
        adjacency: build_adjacency(edges),
        thread_kind: None,
    }
}

fn arc(from: &str, to: &str, kind: &str) -> GraphEdge {
    GraphEdge::new(from, to, kind).one_way()
}

fn seed(id: &str, score: f64) -> Seed {
    Seed {
        id: id.to_owned(),
        score,
    }
}

fn weights(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

fn opts() -> PageRankOptions {
    PageRankOptions {
        damping: 0.5,
        tolerance: 1e-12,
        max_iters: 500,
        max_nodes: 1000,
        max_edges: 10_000,
        edge_weights: BTreeMap::new(),
    }
}

fn run(v: &GraphView, seeds: &[Seed], opts: &PageRankOptions) -> PageRank {
    pagerank(v, seeds, opts).unwrap_or_else(|err| panic!("{err}"))
}

fn assert_scores(got: &PageRank, want: &[(&str, f64)]) {
    assert_eq!(got.scores.len(), want.len());
    for (id, score) in want {
        assert!(
            (got.scores[*id] - score).abs() < 1e-9,
            "{id} scored {}, expected {score}",
            got.scores[*id]
        );
    }
    assert!((got.scores.values().sum::<f64>() - 1.0).abs() < 1e-9);
}

fn bits(got: &PageRank) -> Vec<(&str, u64)> {
    got.scores
        .iter()
        .map(|(id, score)| (id.as_str(), score.to_bits()))
        .collect()
}

fn chain() -> GraphView {
    view(
        &["a", "b", "c"],
        &[arc("a", "b", "supports"), arc("b", "c", "supports")],
    )
}

fn cycle() -> GraphView {
    view(
        &["a", "b", "c"],
        &[
            arc("a", "b", "supports"),
            arc("b", "c", "supports"),
            arc("c", "a", "supports"),
        ],
    )
}

fn star() -> GraphView {
    let edges: Vec<GraphEdge> = ["l1", "l2", "l3", "l4"]
        .iter()
        .map(|leaf| GraphEdge::new("hub", *leaf, "supports"))
        .collect();
    view(&["hub", "l1", "l2", "l3", "l4"], &edges)
}

fn fork() -> GraphView {
    view(
        &["s", "x", "y"],
        &[arc("s", "x", "supports"), arc("s", "y", "about")],
    )
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

fn shuffled<T: Clone>(items: &[T], rng: &mut Rng) -> Vec<T> {
    let mut out = items.to_vec();
    for i in (1..out.len()).rev() {
        out.swap(i, rng.next(i + 1));
    }
    out
}

const KINDS: [&str; 3] = ["supports", "about", "co_occurs"];

fn tangle() -> (Vec<String>, Vec<GraphEdge>) {
    let mut ids: Vec<String> = (0..12).map(|i| format!("n{i:02}")).collect();
    let mut rng = Rng(7);
    let mut edges: Vec<GraphEdge> = Vec::new();
    for i in 0..48 {
        let (a, b) = (rng.next(12), rng.next(12));
        if a == b {
            continue;
        }
        let edge = GraphEdge::new(&ids[a], &ids[b], KINDS[i % 3]);
        edges.push(if i % 4 == 0 { edge.one_way() } else { edge });
    }
    edges.push(GraphEdge::relation("n00", "n05", "depends_on", "n01"));
    edges.push(arc("n03", "sink", "about"));
    ids.push("sink".to_owned());
    ids.push("apart".to_owned());
    (ids, edges)
}

fn tangle_opts() -> PageRankOptions {
    PageRankOptions {
        damping: 0.85,
        edge_weights: weights(&[
            ("supports", 0.1),
            ("about", 0.2),
            ("co_occurs", 0.3),
            ("depends_on", 0.7),
        ]),
        ..opts()
    }
}

fn tangle_seeds() -> Vec<Seed> {
    vec![
        seed("n00", 0.1),
        seed("n04", 0.7),
        seed("n00", 0.2),
        seed("n09", 1.3),
        seed("n00", 0.3),
    ]
}

#[test]
fn a_chain_settles_on_its_closed_form() {
    let got = run(&chain(), &[seed("a", 1.0)], &opts());
    assert!(got.converged);
    assert_scores(
        &got,
        &[("a", 4.0 / 7.0), ("b", 2.0 / 7.0), ("c", 1.0 / 7.0)],
    );
}

#[test]
fn the_iteration_cap_returns_the_scores_so_far_as_not_converged() {
    let capped = PageRankOptions {
        max_iters: 3,
        ..opts()
    };
    let got = run(&chain(), &[seed("a", 1.0)], &capped);
    assert!(!got.converged);
    assert_eq!(got.iterations, 3);
    assert_eq!(
        got.scores.values().copied().collect::<Vec<f64>>(),
        [0.625, 0.25, 0.125]
    );

    let none = PageRankOptions {
        max_iters: 0,
        ..opts()
    };
    let got = run(&chain(), &[seed("a", 1.0)], &none);
    assert!(!got.converged);
    assert_eq!(got.iterations, 0);
    assert_eq!(
        got.scores.values().copied().collect::<Vec<f64>>(),
        [1.0, 0.0, 0.0]
    );
}

#[test]
fn a_star_keeps_two_thirds_on_its_seeded_hub() {
    let got = run(&star(), &[seed("hub", 1.0)], &opts());
    assert!(got.converged);
    let leaf = 1.0 / 12.0;
    assert_scores(
        &got,
        &[
            ("hub", 2.0 / 3.0),
            ("l1", leaf),
            ("l2", leaf),
            ("l3", leaf),
            ("l4", leaf),
        ],
    );
}

#[test]
fn a_cycle_with_one_seed_decays_around_the_loop() {
    let loose = PageRankOptions {
        damping: 0.8,
        ..opts()
    };
    let got = run(&cycle(), &[seed("a", 1.0)], &loose);
    assert!(got.converged);
    assert_scores(
        &got,
        &[("a", 1.0 / 2.44), ("b", 0.8 / 2.44), ("c", 0.64 / 2.44)],
    );
}

#[test]
fn every_process_computes_the_same_bits() {
    let loose = PageRankOptions {
        damping: 0.8,
        ..opts()
    };
    let got = run(&cycle(), &[seed("a", 1.0)], &loose);
    assert_eq!(got.iterations, 127);
    assert_eq!(
        bits(&got),
        [
            ("a", 0x3fda_3ac1_0c97_0be4),
            ("b", 0x3fd4_fbcd_a3ac_253e),
            ("c", 0x3fd0_c971_4fbc_cede),
        ]
    );
}

#[test]
fn a_dangling_node_returns_its_score_to_the_seeds_in_their_proportion() {
    let v = view(
        &["a", "b", "c", "z"],
        &[arc("a", "c", "supports"), arc("b", "c", "supports")],
    );
    let got = run(&v, &[seed("a", 3.0), seed("b", 1.0)], &opts());
    assert!(got.converged);
    assert_scores(
        &got,
        &[("a", 0.5), ("b", 1.0 / 6.0), ("c", 1.0 / 3.0), ("z", 0.0)],
    );
    assert_eq!(got.scores["z"].to_bits(), 0);
}

#[test]
fn an_unseeded_component_scores_exactly_zero() {
    let v = view(
        &["a", "b", "c", "d"],
        &[
            GraphEdge::new("a", "b", "supports"),
            GraphEdge::new("c", "d", "supports"),
        ],
    );
    let got = run(&v, &[seed("a", 1.0)], &opts());
    assert_scores(
        &got,
        &[("a", 2.0 / 3.0), ("b", 1.0 / 3.0), ("c", 0.0), ("d", 0.0)],
    );
    assert_eq!(got.scores["c"].to_bits(), 0);
    assert_eq!(got.scores["d"].to_bits(), 0);
}

#[test]
fn an_edge_that_leaves_the_view_is_not_walked() {
    let v = view(
        &["a", "b"],
        &[arc("a", "b", "supports"), arc("a", "ghost", "supports")],
    );
    let got = run(&v, &[seed("a", 1.0)], &opts());
    assert_scores(&got, &[("a", 2.0 / 3.0), ("b", 1.0 / 3.0)]);
}

#[test]
fn scores_sum_to_one_at_every_pass() {
    let (ids, edges) = tangle();
    let v = view(&ids, &edges);
    for max_iters in [0, 1, 2, 7, 500] {
        let capped = PageRankOptions {
            max_iters,
            ..tangle_opts()
        };
        let got = run(&v, &tangle_seeds(), &capped);
        let sum: f64 = got.scores.values().sum();
        assert!(
            (sum - 1.0).abs() < 1e-12,
            "{max_iters} passes summed to {sum}"
        );
        assert_eq!(got.scores["apart"].to_bits(), 0);
    }
}

#[test]
fn scores_are_bit_equal_however_the_view_and_the_seeds_were_assembled() {
    let (ids, edges) = tangle();
    let seeds = tangle_seeds();
    let base = run(&view(&ids, &edges), &seeds, &tangle_opts());
    assert!(base.converged);
    let mut rng = Rng(11);
    for _ in 0..32 {
        let v = view(&shuffled(&ids, &mut rng), &shuffled(&edges, &mut rng));
        let got = run(&v, &shuffled(&seeds, &mut rng), &tangle_opts());
        assert_eq!(bits(&got), bits(&base));
        assert_eq!(got.iterations, base.iterations);
    }
}

#[test]
fn a_seed_listed_twice_weighs_what_its_entries_add_up_to() {
    let v = view(
        &["a", "b", "c"],
        &[arc("a", "c", "supports"), arc("b", "c", "supports")],
    );
    let split = run(
        &v,
        &[seed("a", 1.0), seed("b", 1.0), seed("a", 2.0)],
        &opts(),
    );
    let whole = run(&v, &[seed("a", 3.0), seed("b", 1.0)], &opts());
    assert_eq!(bits(&split), bits(&whole));
}

#[test]
fn a_view_over_the_node_cap_is_refused() {
    let over = PageRankOptions {
        max_nodes: 2,
        ..opts()
    };
    assert_eq!(
        pagerank(&chain(), &[seed("a", 1.0)], &over),
        Err(PageRankError::TooManyNodes { nodes: 3, max: 2 })
    );
    let at = PageRankOptions {
        max_nodes: 3,
        ..opts()
    };
    assert!(pagerank(&chain(), &[seed("a", 1.0)], &at).is_ok());
}

#[test]
fn a_view_over_the_edge_cap_is_refused() {
    let over = PageRankOptions {
        max_edges: 7,
        ..opts()
    };
    assert_eq!(
        pagerank(&star(), &[seed("hub", 1.0)], &over),
        Err(PageRankError::TooManyEdges { edges: 8, max: 7 })
    );
    let at = PageRankOptions {
        max_edges: 8,
        ..opts()
    };
    assert!(pagerank(&star(), &[seed("hub", 1.0)], &at).is_ok());
}

#[test]
fn an_edge_type_weight_moves_score_toward_the_heavier_type() {
    let even = run(&fork(), &[seed("s", 1.0)], &opts());
    assert_eq!(even.scores["x"].to_bits(), even.scores["y"].to_bits());

    let toward = |kind: &str| PageRankOptions {
        edge_weights: weights(&[(kind, 3.0)]),
        ..opts()
    };
    let got = run(&fork(), &[seed("s", 1.0)], &toward("supports"));
    assert_scores(&got, &[("s", 2.0 / 3.0), ("x", 0.25), ("y", 1.0 / 12.0)]);
    let got = run(&fork(), &[seed("s", 1.0)], &toward("about"));
    assert_scores(&got, &[("s", 2.0 / 3.0), ("x", 1.0 / 12.0), ("y", 0.25)]);
}

#[test]
fn a_zero_weight_takes_an_edge_type_out_of_the_walk() {
    let off = PageRankOptions {
        edge_weights: weights(&[("about", 0.0)]),
        ..opts()
    };
    let got = run(&fork(), &[seed("s", 1.0)], &off);
    assert_scores(&got, &[("s", 2.0 / 3.0), ("x", 1.0 / 3.0), ("y", 0.0)]);

    let all_off = PageRankOptions {
        edge_weights: weights(&[("about", 0.0), ("supports", 0.0)]),
        ..opts()
    };
    let got = run(&fork(), &[seed("s", 1.0)], &all_off);
    assert_scores(&got, &[("s", 1.0), ("x", 0.0), ("y", 0.0)]);
}

#[test]
fn a_relation_label_weight_overrides_the_weight_of_its_kind() {
    let v = view(
        &["s", "x", "y"],
        &[
            GraphEdge::relation("s", "x", "depends_on", "m1").one_way(),
            GraphEdge::relation("s", "y", "owned_by", "m1").one_way(),
        ],
    );
    let by_kind = PageRankOptions {
        edge_weights: weights(&[("relation", 0.5)]),
        ..opts()
    };
    let got = run(&v, &[seed("s", 1.0)], &by_kind);
    assert_eq!(got.scores["x"].to_bits(), got.scores["y"].to_bits());

    let by_label = PageRankOptions {
        edge_weights: weights(&[("relation", 0.5), ("depends_on", 1.5)]),
        ..opts()
    };
    let got = run(&v, &[seed("s", 1.0)], &by_label);
    assert_scores(&got, &[("s", 2.0 / 3.0), ("x", 0.25), ("y", 1.0 / 12.0)]);
}

#[test]
fn missing_unknown_and_weightless_seeds_are_refused() {
    let v = chain();
    assert_eq!(pagerank(&v, &[], &opts()), Err(PageRankError::NoSeeds));
    assert_eq!(
        pagerank(&v, &[seed("a", 1.0), seed("nope", 1.0)], &opts()),
        Err(PageRankError::UnknownSeed("nope".to_owned()))
    );
    for score in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            pagerank(&v, &[seed("a", 1.0), seed("b", score)], &opts()),
            Err(PageRankError::SeedWeight("b".to_owned()))
        );
    }
}

#[test]
fn damping_outside_its_range_is_refused() {
    for damping in [-0.1, 1.0, 1.5, f64::NAN] {
        let bad = PageRankOptions { damping, ..opts() };
        assert_eq!(
            pagerank(&chain(), &[seed("a", 1.0)], &bad),
            Err(PageRankError::Damping)
        );
    }
    let still = PageRankOptions {
        damping: 0.0,
        ..opts()
    };
    let got = run(&chain(), &[seed("a", 1.0)], &still);
    assert_scores(&got, &[("a", 1.0), ("b", 0.0), ("c", 0.0)]);
}

#[test]
fn a_negative_or_non_finite_edge_type_weight_is_refused() {
    for weight in [-0.5, f64::NAN, f64::INFINITY] {
        let bad = PageRankOptions {
            edge_weights: weights(&[("about", 1.0), ("supports", weight)]),
            ..opts()
        };
        assert_eq!(
            pagerank(&chain(), &[seed("a", 1.0)], &bad),
            Err(PageRankError::EdgeWeight("supports".to_owned()))
        );
    }
}

#[test]
fn a_cancelled_run_returns_no_scores() {
    let v = view(&["a", "b"], &[arc("a", "b", "x"), arc("b", "a", "x")]);
    let opts = PageRankOptions {
        damping: 0.85,
        tolerance: 0.0,
        max_iters: 100,
        max_nodes: 10,
        max_edges: 10,
        edge_weights: BTreeMap::new(),
    };
    let seeds = [seed("a", 1.0)];
    let polls = std::cell::Cell::new(0);
    let cancel = || {
        polls.set(polls.get() + 1);
        polls.get() > 3
    };
    assert_eq!(
        pagerank_until(&v, &seeds, &opts, &cancel),
        Err(PageRankError::Cancelled)
    );
    assert_eq!(polls.get(), 4, "stopped on the first poll that said so");
    assert!(pagerank_until(&v, &seeds, &opts, &|| false).is_ok());
}
