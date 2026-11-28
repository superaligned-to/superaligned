//! Leiden community detection over a weighted undirected graph.
//!
//! A pass moves nodes between communities, refines every community into
//! well-connected parts and aggregates on the refined partition, so a
//! community is always connected. Each aggregation is one level of the
//! hierarchy. The quality function is modularity with a resolution parameter;
//! a self-loop counts twice towards its node's strength. A pass starts from
//! the partition the pass before it found, and the run ends when a pass no
//! longer improves modularity.
//!
//! The result is a pure function of the graph and the options. Nodes and
//! edges are sorted before anything is summed, the only randomness is a
//! seeded SplitMix64, and the refinement weighs its candidates with
//! multiplication alone because `f64::exp` is not bit-reproducible across
//! platforms.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

const THETA: f64 = 0.01;
const MOVE_EPS: f64 = 1e-12;
const PASS_EPS: f64 = 1e-10;

#[derive(Clone, Debug, PartialEq)]
pub struct WeightedEdge {
    pub from: String,
    pub to: String,
    pub weight: f64,
}

/// Undirected. Parallel edges sum, a self-loop is allowed, and both ends of
/// an edge must be listed in `nodes`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WeightedGraph {
    pub nodes: Vec<String>,
    pub edges: Vec<WeightedEdge>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeidenOptions {
    /// Above 1 favours more, smaller communities; below 1 fewer, larger ones.
    pub resolution: f64,
    pub seed: u64,
    /// How many passes may run before the run stops without having converged.
    pub max_iterations: usize,
    /// Ceiling on `nodes` as given, before duplicates fold.
    pub max_nodes: usize,
    /// Ceiling on `edges` as given, before parallel edges sum.
    pub max_edges: usize,
}

impl Default for LeidenOptions {
    fn default() -> Self {
        Self {
            resolution: 1.0,
            seed: 0,
            max_iterations: 16,
            max_nodes: 100_000,
            max_edges: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommunityLevel {
    /// The community of each node, indexed like [`Communities::nodes`].
    /// Communities are numbered in the order of their smallest node id.
    pub membership: Vec<usize>,
    pub communities: usize,
    pub modularity: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Communities {
    /// The node ids, sorted, each once.
    pub nodes: Vec<String>,
    /// Finest to coarsest and never empty: every level merges communities of
    /// the level before it, and the last is the final partition.
    pub levels: Vec<CommunityLevel>,
    /// The iteration cap ended the run while passes were still improving.
    pub capped: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LeidenError {
    TooManyNodes {
        got: usize,
        max: usize,
    },
    TooManyEdges {
        got: usize,
        max: usize,
    },
    BadWeight {
        from: String,
        to: String,
        weight: f64,
    },
    UnknownNode {
        id: String,
    },
    BadResolution {
        got: f64,
    },
    Cancelled,
}

impl fmt::Display for LeidenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeidenError::TooManyNodes { got, max } => {
                write!(f, "the graph has {got} nodes, over the cap of {max}")
            }
            LeidenError::TooManyEdges { got, max } => {
                write!(f, "the graph has {got} edges, over the cap of {max}")
            }
            LeidenError::BadWeight { from, to, weight } => write!(
                f,
                "the edge {from} - {to} has weight {weight}; a weight must be finite and not negative"
            ),
            LeidenError::UnknownNode { id } => {
                write!(f, "an edge names {id}, which is not a node of the graph")
            }
            LeidenError::BadResolution { got } => {
                write!(f, "resolution must be finite and not negative (got: {got})")
            }
            LeidenError::Cancelled => write!(f, "community detection was cancelled"),
        }
    }
}

impl std::error::Error for LeidenError {}

type Link = (usize, usize, f64);

struct Net {
    links: Vec<Link>,
    off: Vec<usize>,
    adj: Vec<(usize, f64)>,
    loops: Vec<f64>,
    deg: Vec<f64>,
}

impl Net {
    fn nbrs(&self, v: usize) -> &[(usize, f64)] {
        &self.adj[self.off[v]..self.off[v + 1]]
    }
}

struct Scale {
    total: f64,
    gamma: f64,
    theta: f64,
}

/// Leiden communities of `graph`, as a hierarchy of levels.
///
/// For the same graph and options the result is identical whatever order the
/// nodes and edges are given in. A graph over either cap is refused, as is an
/// edge to an unlisted node and a weight or resolution that is negative or
/// not finite.
pub fn leiden(graph: &WeightedGraph, opts: &LeidenOptions) -> Result<Communities, LeidenError> {
    let never = AtomicBool::new(false);
    leiden_until(graph, opts, &never)
}

/// Leiden communities of `graph`, stopping cooperatively when `cancelled`
/// becomes true.
pub fn leiden_until(
    graph: &WeightedGraph,
    opts: &LeidenOptions,
    cancelled: &AtomicBool,
) -> Result<Communities, LeidenError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(LeidenError::Cancelled);
    }
    if graph.nodes.len() > opts.max_nodes {
        return Err(LeidenError::TooManyNodes {
            got: graph.nodes.len(),
            max: opts.max_nodes,
        });
    }
    if graph.edges.len() > opts.max_edges {
        return Err(LeidenError::TooManyEdges {
            got: graph.edges.len(),
            max: opts.max_edges,
        });
    }
    if !(opts.resolution.is_finite() && opts.resolution >= 0.0) {
        return Err(LeidenError::BadResolution {
            got: opts.resolution,
        });
    }
    let mut nodes: Vec<String> = graph.nodes.clone();
    nodes.sort_unstable();
    nodes.dedup();
    let n = nodes.len();
    let mut raw: Vec<Link> = Vec::with_capacity(graph.edges.len());
    for e in &graph.edges {
        if !(e.weight.is_finite() && e.weight >= 0.0) {
            return Err(LeidenError::BadWeight {
                from: e.from.clone(),
                to: e.to.clone(),
                weight: e.weight,
            });
        }
        let a = index(&nodes, &e.from)?;
        let b = index(&nodes, &e.to)?;
        if e.weight > 0.0 {
            raw.push((a, b, e.weight));
        }
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(LeidenError::Cancelled);
    }
    let base = net(n, raw);
    let total: f64 = base.deg.iter().sum();
    let mut levels = vec![CommunityLevel {
        membership: (0..n).collect(),
        communities: n,
        modularity: 0.0,
    }];
    if total == 0.0 {
        return Ok(Communities {
            nodes,
            levels,
            capped: false,
        });
    }
    let sc = Scale {
        total,
        gamma: opts.resolution / total,
        theta: THETA * total / (2.0 * base.links.len() as f64),
    };
    levels[0].modularity = quality(&base, &sc);
    let mut rng = opts.seed;
    let mut capped = true;
    for _ in 0..opts.max_iterations {
        if cancelled.load(Ordering::Acquire) {
            return Err(LeidenError::Cancelled);
        }
        let top = &levels[levels.len() - 1];
        let cur = pass(&base, &top.membership, &sc, &mut rng, cancelled)?;
        let better = cur
            .last()
            .is_some_and(|l| l.modularity > top.modularity + PASS_EPS);
        if !better {
            capped = false;
            break;
        }
        levels = cur;
    }
    Ok(Communities {
        nodes,
        levels,
        capped,
    })
}

fn index(nodes: &[String], id: &str) -> Result<usize, LeidenError> {
    nodes
        .binary_search_by(|x| x.as_str().cmp(id))
        .map_err(|_| LeidenError::UnknownNode { id: id.to_owned() })
}

fn net(n: usize, mut links: Vec<Link>) -> Net {
    for l in &mut links {
        *l = (l.0.min(l.1), l.0.max(l.1), l.2);
    }
    links.sort_unstable_by(|x, y| x.0.cmp(&y.0).then(x.1.cmp(&y.1)).then(x.2.total_cmp(&y.2)));
    links.dedup_by(|x, kept| {
        let same = x.0 == kept.0 && x.1 == kept.1;
        if same {
            kept.2 += x.2;
        }
        same
    });
    let mut loops = vec![0.0; n];
    let mut off = vec![0usize; n + 1];
    for &(a, b, w) in &links {
        if a == b {
            loops[a] = w;
        } else {
            off[a + 1] += 1;
            off[b + 1] += 1;
        }
    }
    for v in 0..n {
        off[v + 1] += off[v];
    }
    let mut pos = off.clone();
    let mut adj = vec![(0usize, 0.0f64); off[n]];
    for &(a, b, w) in &links {
        if a != b {
            adj[pos[a]] = (b, w);
            pos[a] += 1;
            adj[pos[b]] = (a, w);
            pos[b] += 1;
        }
    }
    let deg = (0..n)
        .map(|v| adj[off[v]..off[v + 1]].iter().map(|x| x.1).sum::<f64>() + 2.0 * loops[v])
        .collect();
    Net {
        links,
        off,
        adj,
        loops,
        deg,
    }
}

fn quality(net: &Net, sc: &Scale) -> f64 {
    net.loops
        .iter()
        .zip(&net.deg)
        .map(|(l, k)| (2.0 * l - k * k * sc.gamma) / sc.total)
        .sum()
}

fn pass(
    base: &Net,
    start: &[usize],
    sc: &Scale,
    rng: &mut u64,
    cancelled: &AtomicBool,
) -> Result<Vec<CommunityLevel>, LeidenError> {
    let mut levels: Vec<CommunityLevel> = Vec::new();
    let mut at: Vec<usize> = (0..start.len()).collect();
    let mut part: Vec<usize> = start.to_vec();
    let mut agg: Option<Net> = None;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(LeidenError::Cancelled);
        }
        let cur = agg.as_ref().unwrap_or(base);
        move_nodes(cur, &mut part, sc, rng, cancelled)?;
        let (fine, cnt) = compact(&refine(cur, &part, sc, rng, cancelled)?);
        if cnt == fine.len() {
            return Ok(levels);
        }
        for x in &mut at {
            *x = fine[*x];
        }
        let (old, _) = compact(&part);
        part = vec![0; cnt];
        for (v, &c) in fine.iter().enumerate() {
            part[c] = old[v];
        }
        let next = net(
            cnt,
            cur.links
                .iter()
                .map(|&(a, b, w)| (fine[a], fine[b], w))
                .collect(),
        );
        levels.push(CommunityLevel {
            membership: at.clone(),
            communities: cnt,
            modularity: quality(&next, sc),
        });
        agg = Some(next);
    }
}

fn compact(ids: &[usize]) -> (Vec<usize>, usize) {
    let mut map = vec![usize::MAX; ids.len()];
    let mut cnt = 0;
    let out = ids
        .iter()
        .map(|&c| {
            if map[c] == usize::MAX {
                map[c] = cnt;
                cnt += 1;
            }
            map[c]
        })
        .collect();
    (out, cnt)
}

fn move_nodes(
    net: &Net,
    part: &mut [usize],
    sc: &Scale,
    rng: &mut u64,
    cancelled: &AtomicBool,
) -> Result<(), LeidenError> {
    let n = part.len();
    let mut tot = vec![0.0; n];
    let mut cnt = vec![0usize; n];
    for v in 0..n {
        tot[part[v]] += net.deg[v];
        cnt[part[v]] += 1;
    }
    let mut free: Vec<usize> = (0..n).filter(|&c| cnt[c] == 0).collect();
    let mut queue: VecDeque<usize> = shuffled(n, rng).into();
    let mut queued = vec![true; n];
    let mut kin = vec![0.0; n];
    let mut seen: Vec<usize> = Vec::new();
    let mut steps = 0usize;
    while let Some(v) = queue.pop_front() {
        steps = steps.wrapping_add(1);
        if (steps & 255) == 0 && cancelled.load(Ordering::Acquire) {
            return Err(LeidenError::Cancelled);
        }
        queued[v] = false;
        let own = part[v];
        let k = net.deg[v];
        for &(u, w) in net.nbrs(v) {
            let c = part[u];
            if kin[c] == 0.0 {
                seen.push(c);
            }
            kin[c] += w;
        }
        let rest = if cnt[own] == 1 { 0.0 } else { tot[own] - k };
        let stay = kin[own] - k * rest * sc.gamma;
        let mut best = own;
        let mut gain = stay;
        for &c in &seen {
            let g = kin[c] - k * tot[c] * sc.gamma;
            if c != own && g > gain {
                best = c;
                gain = g;
            }
        }
        for &c in &seen {
            kin[c] = 0.0;
        }
        seen.clear();
        let eps = MOVE_EPS * k;
        let dst = if gain < -eps {
            free.pop()
        } else if gain > stay + eps {
            Some(best)
        } else {
            None
        };
        let Some(dst) = dst else { continue };
        tot[own] = rest;
        cnt[own] -= 1;
        if cnt[own] == 0 {
            free.push(own);
        }
        tot[dst] += k;
        cnt[dst] += 1;
        part[v] = dst;
        for &(u, _) in net.nbrs(v) {
            if part[u] != dst && !queued[u] {
                queued[u] = true;
                queue.push_back(u);
            }
        }
    }
    Ok(())
}

fn refine(
    net: &Net,
    part: &[usize],
    sc: &Scale,
    rng: &mut u64,
    cancelled: &AtomicBool,
) -> Result<Vec<usize>, LeidenError> {
    let n = part.len();
    let mut fine: Vec<usize> = (0..n).collect();
    let mut tot: Vec<f64> = net.deg.clone();
    let mut alone = vec![true; n];
    let mut whole = vec![0.0; n];
    let mut ext = vec![0.0; n];
    for v in 0..n {
        whole[part[v]] += net.deg[v];
        for &(u, w) in net.nbrs(v) {
            if part[u] == part[v] {
                ext[v] += w;
            }
        }
    }
    let mut kin = vec![0.0; n];
    let mut seen: Vec<usize> = Vec::new();
    let mut cand: Vec<(usize, f64)> = Vec::new();
    for (idx, v) in shuffled(n, rng).into_iter().enumerate() {
        if (idx & 255) == 0 && cancelled.load(Ordering::Acquire) {
            return Err(LeidenError::Cancelled);
        }
        let p = part[v];
        let k = net.deg[v];
        if !alone[v] || ext[v] < k * (whole[p] - k) * sc.gamma {
            continue;
        }
        for &(u, w) in net.nbrs(v) {
            if part[u] != p {
                continue;
            }
            let c = fine[u];
            if kin[c] == 0.0 {
                seen.push(c);
            }
            kin[c] += w;
        }
        cand.clear();
        cand.push((v, 0.0));
        for &c in &seen {
            let gain = kin[c] - k * tot[c] * sc.gamma;
            if gain >= 0.0 && ext[c] >= tot[c] * (whole[p] - tot[c]) * sc.gamma {
                cand.push((c, gain));
            }
        }
        let dst = if cand.len() > 1 {
            pick(&mut cand, sc.theta, rng)
        } else {
            v
        };
        if dst != v {
            ext[dst] += ext[v] - 2.0 * kin[dst];
            tot[dst] += k;
            fine[v] = dst;
            alone[dst] = false;
        }
        for &c in &seen {
            kin[c] = 0.0;
        }
        seen.clear();
    }
    Ok(fine)
}

fn pick(cand: &mut [(usize, f64)], theta: f64, rng: &mut u64) -> usize {
    let top = cand.iter().fold(0.0, |m: f64, c| m.max(c.1));
    let mut sum = 0.0;
    for c in cand.iter_mut() {
        c.1 = boltzmann((c.1 - top) / theta);
        sum += c.1;
    }
    let mut r = unit(rng) * sum;
    let mut out = cand[0].0;
    for &(c, w) in cand.iter() {
        out = c;
        if r < w {
            break;
        }
        r -= w;
    }
    out
}

fn boltzmann(x: f64) -> f64 {
    let mut y = (1.0 + x / 1024.0).max(0.0);
    for _ in 0..10 {
        y *= y;
    }
    y
}

fn next(rng: &mut u64) -> u64 {
    *rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *rng;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit(rng: &mut u64) -> f64 {
    (next(rng) >> 11) as f64 / (1u64 << 53) as f64
}

fn below(rng: &mut u64, n: usize) -> usize {
    ((u128::from(next(rng)) * n as u128) >> 64) as usize
}

fn shuffled(n: usize, rng: &mut u64) -> Vec<usize> {
    let mut out: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        out.swap(i, below(rng, i + 1));
    }
    out
}

#[cfg(test)]
#[path = "leiden_tests.rs"]
mod tests;
