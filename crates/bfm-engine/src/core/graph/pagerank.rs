//! Personalized PageRank over a graph view.
//!
//! Score starts on the seeds and follows edges in proportion to their weight.
//! Each pass a fixed share returns to the seeds, and so does whatever reaches
//! a node with no way out. Nodes are indexed in id order and every sum runs in
//! that order, so one view and one seed set give the same bits however either
//! was assembled.

use std::collections::BTreeMap;

use crate::core::graph::traverse::{GraphView, Seed};
use crate::core::graph::types::GraphEdge;

#[derive(Clone, Debug, PartialEq)]
pub struct PageRankOptions {
    /// The share of a node's score that follows its edges each pass; the rest
    /// returns to the seeds. From 0 up to, not including, 1.
    pub damping: f64,
    /// A pass that moves the scores by no more than this in total ends the run
    /// as converged.
    pub tolerance: f64,
    /// The pass ceiling. Reaching it returns the scores so far, unconverged.
    pub max_iters: usize,
    /// A view with more nodes than this is refused.
    pub max_nodes: usize,
    /// A view with more adjacency entries than this is refused. A
    /// bidirectional edge is two entries.
    pub max_edges: usize,
    /// Weight per edge type: a relation's label when listed, otherwise the
    /// edge kind, otherwise 1.0. A weight of 0 takes the type out of the walk.
    pub edge_weights: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PageRank {
    /// One score per node of the view, in id order, summing to 1.
    pub scores: BTreeMap<String, f64>,
    pub iterations: usize,
    pub converged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageRankError {
    TooManyNodes {
        nodes: usize,
        max: usize,
    },
    TooManyEdges {
        edges: usize,
        max: usize,
    },
    Damping,
    EdgeWeight(String),
    NoSeeds,
    UnknownSeed(String),
    SeedWeight(String),
    /// The caller stopped the run; no scores are returned.
    Cancelled,
}

impl std::fmt::Display for PageRankError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PageRankError::TooManyNodes { nodes, max } => {
                write!(f, "the graph has {nodes} nodes, over the limit of {max}")
            }
            PageRankError::TooManyEdges { edges, max } => {
                write!(f, "the graph has {edges} edges, over the limit of {max}")
            }
            PageRankError::Damping => f.write_str("damping must be at least 0 and below 1"),
            PageRankError::EdgeWeight(kind) => {
                write!(
                    f,
                    "the weight of edge type {kind} must be finite and at least 0"
                )
            }
            PageRankError::NoSeeds => f.write_str("at least one seed is required"),
            PageRankError::UnknownSeed(id) => write!(f, "seed {id} is not a node of the graph"),
            PageRankError::SeedWeight(id) => {
                write!(f, "the weight of seed {id} must be finite and above 0")
            }
            PageRankError::Cancelled => f.write_str("the run was cancelled"),
        }
    }
}

impl std::error::Error for PageRankError {}

/// Scores every node of `view` by its relevance to `seeds`, a seed's `score`
/// being its weight; a seed listed twice adds up.
///
/// Edges are walked the way the adjacency lists them, between nodes of the
/// view only. An edge's validity, stamped weight and confidence are not read.
pub fn pagerank(
    view: &GraphView,
    seeds: &[Seed],
    opts: &PageRankOptions,
) -> Result<PageRank, PageRankError> {
    pagerank_until(view, seeds, opts, &|| false)
}

/// [`pagerank`], polling `cancel` before every pass. A request that timed out
/// drops its future but not the thread doing the work; the flag `cancel` reads
/// is how that thread learns to stop.
///
/// # Errors
///
/// As [`pagerank`], and [`PageRankError::Cancelled`] when `cancel` answered
/// true.
pub fn pagerank_until(
    view: &GraphView,
    seeds: &[Seed],
    opts: &PageRankOptions,
    cancel: &dyn Fn() -> bool,
) -> Result<PageRank, PageRankError> {
    let n = view.nodes.len();
    if n > opts.max_nodes {
        return Err(PageRankError::TooManyNodes {
            nodes: n,
            max: opts.max_nodes,
        });
    }
    let edges: usize = view.adjacency.values().map(Vec::len).sum();
    if edges > opts.max_edges {
        return Err(PageRankError::TooManyEdges {
            edges,
            max: opts.max_edges,
        });
    }
    let d = opts.damping;
    if !(0.0..1.0).contains(&d) {
        return Err(PageRankError::Damping);
    }
    if let Some((kind, _)) = opts
        .edge_weights
        .iter()
        .find(|(_, w)| !(w.is_finite() && **w >= 0.0))
    {
        return Err(PageRankError::EdgeWeight(kind.clone()));
    }

    let ids: Vec<&str> = view.nodes.keys().map(String::as_str).collect();
    let seed: Vec<f64> = seed_dist(&ids, seeds)?;
    let (offsets, arcs) = transitions(view, &ids, &opts.edge_weights);
    let sinks: Vec<usize> = (0..n).filter(|&i| offsets[i] == offsets[i + 1]).collect();

    let mut rank: Vec<f64> = seed.clone();
    let mut next: Vec<f64> = vec![0.0; n];
    let mut iterations: usize = 0;
    let mut converged = false;
    while !converged && iterations < opts.max_iters {
        if cancel() {
            return Err(PageRankError::Cancelled);
        }
        let lost: f64 = sinks.iter().map(|&i| rank[i]).sum();
        let back = (1.0 - d) + d * lost;
        for (x, s) in next.iter_mut().zip(&seed) {
            *x = s * back;
        }
        for (i, r) in rank.iter().enumerate() {
            let share = d * r;
            for (j, p) in &arcs[offsets[i]..offsets[i + 1]] {
                next[*j] += share * p;
            }
        }
        let delta: f64 = rank.iter().zip(&next).map(|(a, b)| (a - b).abs()).sum();
        std::mem::swap(&mut rank, &mut next);
        iterations += 1;
        converged = delta <= opts.tolerance;
    }

    Ok(PageRank {
        scores: ids.iter().map(|id| (*id).to_owned()).zip(rank).collect(),
        iterations,
        converged,
    })
}

fn seed_dist(ids: &[&str], seeds: &[Seed]) -> Result<Vec<f64>, PageRankError> {
    if seeds.is_empty() {
        return Err(PageRankError::NoSeeds);
    }
    let mut sorted: Vec<&Seed> = seeds.iter().collect();
    sorted.sort_unstable_by(|a, b| a.id.cmp(&b.id).then(a.score.total_cmp(&b.score)));
    let mut dist: Vec<f64> = vec![0.0; ids.len()];
    for s in sorted {
        let Ok(idx) = ids.binary_search(&s.id.as_str()) else {
            return Err(PageRankError::UnknownSeed(s.id.clone()));
        };
        if !(s.score.is_finite() && s.score > 0.0) {
            return Err(PageRankError::SeedWeight(s.id.clone()));
        }
        dist[idx] += s.score;
    }
    let total: f64 = dist.iter().sum();
    for x in &mut dist {
        *x /= total;
    }
    Ok(dist)
}

fn transitions(
    view: &GraphView,
    ids: &[&str],
    weights: &BTreeMap<String, f64>,
) -> (Vec<usize>, Vec<(usize, f64)>) {
    let mut offsets: Vec<usize> = Vec::with_capacity(ids.len() + 1);
    let mut arcs: Vec<(usize, f64)> = Vec::new();
    offsets.push(0);
    for id in ids {
        let start = arcs.len();
        for edge in view.adjacency.get(*id).map_or(&[][..], Vec::as_slice) {
            let to = if edge.from == *id {
                &edge.to
            } else {
                &edge.from
            };
            let w = edge_weight(edge, weights);
            if w > 0.0
                && let Ok(j) = ids.binary_search(&to.as_str())
            {
                arcs.push((j, w));
            }
        }
        let out = &mut arcs[start..];
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let total: f64 = out.iter().map(|arc| arc.1).sum();
        for arc in out {
            arc.1 /= total;
        }
        offsets.push(arcs.len());
    }
    (offsets, arcs)
}

fn edge_weight(edge: &GraphEdge, weights: &BTreeMap<String, f64>) -> f64 {
    edge.label
        .as_deref()
        .and_then(|label| weights.get(label))
        .or_else(|| weights.get(&edge.kind))
        .copied()
        .unwrap_or(1.0)
}

#[cfg(test)]
#[path = "pagerank_tests.rs"]
mod tests;
