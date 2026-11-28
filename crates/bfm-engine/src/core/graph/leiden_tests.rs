use super::*;

type Pair = (usize, usize, f64);

const KARATE: [usize; 156] = [
    2, 1, 3, 1, 3, 2, 4, 1, 4, 2, 4, 3, 5, 1, 6, 1, 7, 1, 7, 5, 7, 6, 8, 1, 8, 2, 8, 3, 8, 4, 9, 1,
    9, 3, 10, 3, 11, 1, 11, 5, 11, 6, 12, 1, 13, 1, 13, 4, 14, 1, 14, 2, 14, 3, 14, 4, 17, 6, 17,
    7, 18, 1, 18, 2, 20, 1, 20, 2, 22, 1, 22, 2, 26, 24, 26, 25, 28, 3, 28, 24, 28, 25, 29, 3, 30,
    24, 30, 27, 31, 2, 31, 9, 32, 1, 32, 25, 32, 26, 32, 29, 33, 3, 33, 9, 33, 15, 33, 16, 33, 19,
    33, 21, 33, 23, 33, 24, 33, 30, 33, 31, 33, 32, 34, 9, 34, 10, 34, 14, 34, 15, 34, 16, 34, 19,
    34, 20, 34, 21, 34, 23, 34, 24, 34, 27, 34, 28, 34, 29, 34, 30, 34, 31, 34, 32, 34, 33,
];

const KARATE_BEST: [usize; 34] = [
    0, 0, 0, 0, 1, 1, 1, 0, 2, 2, 1, 0, 0, 0, 2, 2, 1, 0, 2, 0, 2, 0, 2, 3, 3, 3, 2, 3, 3, 2, 2, 3,
    2, 2,
];

const KARATE_FINE: [usize; 34] = [
    0, 1, 2, 0, 3, 4, 4, 0, 5, 6, 3, 0, 0, 2, 6, 6, 4, 1, 6, 1, 6, 1, 6, 7, 8, 7, 9, 8, 10, 9, 5,
    10, 6, 6,
];

fn id(i: usize) -> String {
    format!("n{i:04}")
}

fn graph(n: usize, pairs: &[Pair]) -> WeightedGraph {
    WeightedGraph {
        nodes: (0..n).map(id).collect(),
        edges: pairs
            .iter()
            .map(|&(a, b, weight)| WeightedEdge {
                from: id(a),
                to: id(b),
                weight,
            })
            .collect(),
    }
}

fn opts() -> LeidenOptions {
    LeidenOptions::default()
}

fn run(g: &WeightedGraph, opts: &LeidenOptions) -> Communities {
    leiden(g, opts).unwrap_or_else(|err| panic!("{err}"))
}

fn top(out: &Communities) -> &CommunityLevel {
    &out.levels[out.levels.len() - 1]
}

fn clique(pairs: &mut Vec<Pair>, from: usize, len: usize) {
    for a in from..from + len {
        for b in a + 1..from + len {
            pairs.push((a, b, 1.0));
        }
    }
}

fn two_cliques() -> WeightedGraph {
    let mut pairs: Vec<Pair> = Vec::new();
    clique(&mut pairs, 0, 5);
    clique(&mut pairs, 5, 5);
    pairs.push((4, 5, 1.0));
    graph(10, &pairs)
}

fn two_triangles(extra: &[Pair]) -> WeightedGraph {
    let mut pairs: Vec<Pair> = Vec::new();
    clique(&mut pairs, 0, 3);
    clique(&mut pairs, 3, 3);
    pairs.extend_from_slice(extra);
    graph(7, &pairs)
}

fn ring(cliques: usize, len: usize) -> WeightedGraph {
    let mut pairs: Vec<Pair> = Vec::new();
    for i in 0..cliques {
        clique(&mut pairs, i * len, len);
        pairs.push((i * len, ((i + 1) % cliques) * len + 1, 1.0));
    }
    graph(cliques * len, &pairs)
}

fn karate() -> WeightedGraph {
    let pairs: Vec<Pair> = KARATE
        .chunks(2)
        .map(|p| (p[0] - 1, p[1] - 1, 1.0))
        .collect();
    graph(34, &pairs)
}

fn random(n: usize, edges: usize, seed: u64) -> WeightedGraph {
    let mut rng = seed;
    let pairs: Vec<Pair> = (0..edges)
        .map(|_| {
            (
                below(&mut rng, n),
                below(&mut rng, n),
                0.25 + unit(&mut rng),
            )
        })
        .collect();
    graph(n, &pairs)
}

fn mixed(g: &WeightedGraph, seed: u64) -> WeightedGraph {
    let mut rng = seed;
    let nodes = shuffled(g.nodes.len(), &mut rng)
        .into_iter()
        .map(|i| g.nodes[i].clone())
        .collect();
    let edges = shuffled(g.edges.len(), &mut rng)
        .into_iter()
        .map(|i| {
            let e = &g.edges[i];
            let (from, to) = if i % 2 == 0 {
                (&e.from, &e.to)
            } else {
                (&e.to, &e.from)
            };
            WeightedEdge {
                from: from.clone(),
                to: to.clone(),
                weight: e.weight,
            }
        })
        .collect();
    WeightedGraph { nodes, edges }
}

fn ends(g: &WeightedGraph, out: &Communities) -> Vec<Pair> {
    let at = |id: &str| {
        out.nodes
            .binary_search_by(|x| x.as_str().cmp(id))
            .unwrap_or_else(|_| panic!("{id} is not a node"))
    };
    g.edges
        .iter()
        .map(|e| (at(&e.from), at(&e.to), e.weight))
        .collect()
}

fn modularity(g: &WeightedGraph, out: &Communities, membership: &[usize], gamma: f64) -> f64 {
    let n = membership.iter().max().map_or(0, |c| c + 1);
    let mut inner = vec![0.0; n];
    let mut tot = vec![0.0; n];
    let mut m = 0.0;
    for (a, b, w) in ends(g, out) {
        let (ca, cb) = (membership[a], membership[b]);
        m += w;
        tot[ca] += w;
        tot[cb] += w;
        if ca == cb {
            inner[ca] += w;
        }
    }
    (0..n)
        .map(|c| inner[c] / m - gamma * (tot[c] / (2.0 * m)).powi(2))
        .sum()
}

fn connected(g: &WeightedGraph, out: &Communities, level: &CommunityLevel) -> bool {
    let n = out.nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (a, b, w) in ends(g, out) {
        if w > 0.0 && level.membership[a] == level.membership[b] {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    let mut seen = vec![false; n];
    let mut reached = vec![false; level.communities];
    for v in 0..n {
        if seen[v] {
            continue;
        }
        if reached[level.membership[v]] {
            return false;
        }
        reached[level.membership[v]] = true;
        seen[v] = true;
        let mut stack = vec![v];
        while let Some(x) = stack.pop() {
            for &y in &adj[x] {
                if !seen[y] {
                    seen[y] = true;
                    stack.push(y);
                }
            }
        }
    }
    true
}

fn canonical(level: &CommunityLevel) -> bool {
    let mut next = 0;
    for &c in &level.membership {
        if c > next {
            return false;
        }
        if c == next {
            next += 1;
        }
    }
    next == level.communities
}

fn nests(fine: &CommunityLevel, coarse: &CommunityLevel) -> bool {
    let mut parent = vec![usize::MAX; fine.communities];
    fine.membership
        .iter()
        .zip(&coarse.membership)
        .all(|(&f, &c)| {
            if parent[f] == usize::MAX {
                parent[f] = c;
            }
            parent[f] == c
        })
}

fn largest(level: &CommunityLevel) -> usize {
    let mut sizes = vec![0usize; level.communities];
    for &c in &level.membership {
        sizes[c] += 1;
    }
    sizes.into_iter().max().unwrap_or(0)
}

fn sound(g: &WeightedGraph, out: &Communities, gamma: f64) {
    assert!(!out.levels.is_empty());
    for level in &out.levels {
        assert_eq!(level.membership.len(), out.nodes.len());
        assert!(
            canonical(level),
            "communities are not numbered by smallest id"
        );
        assert!(connected(g, out, level), "a community is disconnected");
        let q = modularity(g, out, &level.membership, gamma);
        assert!(
            (level.modularity - q).abs() < 1e-9,
            "{} is not {q}",
            level.modularity
        );
    }
    for pair in out.levels.windows(2) {
        assert!(
            nests(&pair[0], &pair[1]),
            "a coarser level split a community"
        );
        assert!(pair[1].communities < pair[0].communities);
    }
}

#[test]
fn two_cliques_joined_by_one_bridge_split_at_the_bridge() {
    let g = two_cliques();
    let out = run(&g, &opts());
    sound(&g, &out, 1.0);
    assert_eq!(top(&out).membership, [0, 0, 0, 0, 0, 1, 1, 1, 1, 1]);
    assert_eq!(top(&out).communities, 2);
    assert!(!out.capped);
}

#[test]
fn a_ring_of_cliques_keeps_each_clique_whole_and_resolution_sets_the_grain() {
    let g = ring(8, 5);
    let at = |resolution: f64| {
        let out = run(
            &g,
            &LeidenOptions {
                resolution,
                ..opts()
            },
        );
        sound(&g, &out, resolution);
        out
    };
    let (coarse, mid, fine) = (at(0.1), at(1.0), at(12.0));
    let cliques: Vec<usize> = (0..40).map(|i| i / 5).collect();
    assert_eq!(top(&mid).membership, cliques);
    assert_eq!(coarse.levels[0].membership, cliques);
    assert!(
        coarse.levels.len() > 1,
        "the merged cliques are a second level"
    );
    assert!(top(&coarse).communities < top(&mid).communities);
    assert!(top(&mid).communities < top(&fine).communities);
    assert!(largest(top(&coarse)) > largest(top(&mid)));
    assert!(largest(top(&mid)) > largest(top(&fine)));
}

#[test]
fn the_karate_club_lands_within_a_hundredth_of_its_known_optimum() {
    let g = karate();
    for seed in 0..16 {
        let out = run(&g, &LeidenOptions { seed, ..opts() });
        sound(&g, &out, 1.0);
        let best = modularity(&g, &out, &KARATE_BEST, 1.0);
        assert!((best - 0.4198).abs() < 1e-4, "the optimum reads {best}");
        let q = top(&out).modularity;
        assert!(q >= best - 0.01, "seed {seed} stopped at {q}, under {best}");
    }
}

#[test]
fn a_fixed_seed_gives_the_same_levels_in_every_process() {
    let g = karate();
    let out = run(&g, &opts());
    assert_eq!(out.levels.len(), 2);
    assert_eq!(out.levels[0].membership, KARATE_FINE);
    assert_eq!(out.levels[1].membership, KARATE_BEST);
    assert_eq!(out, run(&g, &opts()));
    let other = run(&g, &LeidenOptions { seed: 1, ..opts() });
    assert_ne!(out.levels[0], other.levels[0], "the seed changes nothing");
}

#[test]
fn membership_is_identical_whatever_order_nodes_and_edges_arrive_in() {
    for g in [karate(), ring(8, 5), random(200, 700, 7)] {
        for seed in [0, 9] {
            let o = LeidenOptions { seed, ..opts() };
            let out = run(&g, &o);
            for mix in 1..6 {
                assert_eq!(run(&mixed(&g, mix), &o), out);
            }
        }
    }
}

#[test]
fn every_level_is_connected_and_merges_the_level_below() {
    for seed in 0..12 {
        for resolution in [0.3, 1.0, 3.0] {
            let o = LeidenOptions {
                seed,
                resolution,
                ..opts()
            };
            let dense = random(250, 800, seed);
            let out = run(&dense, &o);
            sound(&dense, &out, resolution);
            assert!(out.levels.len() > 1);
            let sparse = random(250, 200, seed);
            sound(&sparse, &run(&sparse, &o), resolution);
        }
    }
}

#[test]
fn a_disconnected_graph_never_joins_its_components() {
    let g = two_triangles(&[]);
    for resolution in [0.0, 1.0] {
        let out = run(
            &g,
            &LeidenOptions {
                resolution,
                ..opts()
            },
        );
        sound(&g, &out, resolution);
        assert_eq!(top(&out).membership, [0, 0, 0, 1, 1, 1, 2]);
    }
}

#[test]
fn an_empty_graph_and_a_graph_without_edges_give_one_trivial_level() {
    let level = |n: usize| CommunityLevel {
        membership: (0..n).collect(),
        communities: n,
        modularity: 0.0,
    };
    for n in [0, 1, 3] {
        let out = run(&graph(n, &[]), &opts());
        assert_eq!(out.nodes, (0..n).map(id).collect::<Vec<String>>());
        assert_eq!(out.levels, [level(n)]);
        assert!(!out.capped);
    }
}

#[test]
fn parallel_edges_sum_and_a_zero_weight_joins_nothing() {
    let apart = run(&two_triangles(&[]), &opts());
    assert_eq!(run(&two_triangles(&[(2, 3, 0.0)]), &opts()), apart);
    let heavy = run(&two_triangles(&[(2, 3, 9.0)]), &opts());
    let split = run(
        &two_triangles(&[(2, 3, 4.0), (3, 2, 1.0), (2, 3, 4.0)]),
        &opts(),
    );
    assert_eq!(split, heavy);
    assert_ne!(heavy, apart);
}

#[test]
fn a_self_loop_counts_twice_towards_the_strength_of_its_node() {
    let plain = graph(2, &[(0, 1, 1.0)]);
    assert_eq!(top(&run(&plain, &opts())).membership, [0, 0]);
    let looped = graph(2, &[(0, 1, 1.0), (0, 0, 5.0), (1, 1, 5.0)]);
    let out = run(&looped, &opts());
    sound(&looped, &out, 1.0);
    assert_eq!(top(&out).membership, [0, 1]);
}

#[test]
fn a_node_listed_twice_is_one_node() {
    let mut g = two_cliques();
    let once = run(&g, &opts());
    g.nodes.push(id(3));
    assert_eq!(run(&g, &opts()), once);
}

#[test]
fn a_graph_over_either_cap_is_refused_and_one_at_the_cap_is_not() {
    let g = two_cliques();
    let tight = LeidenOptions {
        max_nodes: 10,
        max_edges: 21,
        ..opts()
    };
    assert_eq!(run(&g, &tight), run(&g, &opts()));
    let nodes = leiden(
        &g,
        &LeidenOptions {
            max_nodes: 9,
            ..tight
        },
    );
    assert_eq!(nodes, Err(LeidenError::TooManyNodes { got: 10, max: 9 }));
    let edges = leiden(
        &g,
        &LeidenOptions {
            max_edges: 20,
            ..tight
        },
    );
    assert_eq!(edges, Err(LeidenError::TooManyEdges { got: 21, max: 20 }));
    assert_eq!(
        LeidenError::TooManyEdges { got: 21, max: 20 }.to_string(),
        "the graph has 21 edges, over the cap of 20"
    );
}

#[test]
fn a_weight_that_is_negative_or_not_finite_is_refused() {
    for weight in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = leiden(&graph(2, &[(0, 1, weight)]), &opts());
        assert!(
            matches!(&err, Err(LeidenError::BadWeight { from, to, .. }) if *from == id(0) && *to == id(1)),
            "{weight} gave {err:?}"
        );
    }
}

#[test]
fn an_edge_to_an_unlisted_node_and_a_bad_resolution_are_refused() {
    let err = leiden(&graph(2, &[(0, 2, 1.0)]), &opts());
    assert_eq!(err, Err(LeidenError::UnknownNode { id: id(2) }));
    for resolution in [-0.5, f64::NAN, f64::INFINITY] {
        let err = leiden(
            &two_cliques(),
            &LeidenOptions {
                resolution,
                ..opts()
            },
        );
        assert!(
            matches!(err, Err(LeidenError::BadResolution { .. })),
            "{resolution} gave {err:?}"
        );
    }
}

#[test]
fn the_iteration_cap_returns_the_best_partition_so_far_and_says_so() {
    let capped = |g: &WeightedGraph, max_iterations: usize| {
        run(
            g,
            &LeidenOptions {
                max_iterations,
                ..opts()
            },
        )
    };
    let g = two_cliques();
    let full = run(&g, &opts());
    assert!(!full.capped);
    let one = capped(&g, 1);
    assert!(one.capped);
    assert_eq!(one.levels, full.levels);
    let none = capped(&g, 0);
    assert!(none.capped);
    assert_eq!(top(&none).communities, 10);
    let g = karate();
    let reached: Vec<f64> = (0..5).map(|n| top(&capped(&g, n)).modularity).collect();
    assert!(reached.windows(2).all(|w| w[0] <= w[1]), "{reached:?}");
    assert!(reached[0] < reached[1]);
}

#[test]
fn leiden_until_stops_when_cancelled() {
    let g = karate();
    let flag = AtomicBool::new(true);
    assert_eq!(
        leiden_until(&g, &opts(), &flag),
        Err(LeidenError::Cancelled)
    );
}
