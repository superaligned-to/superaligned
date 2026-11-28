//! Graph retrieval primitives: traversal, shortest paths, and Personalized
//! PageRank over a graph snapshot as of an instant and revision, with
//! cooperative cancellation when a caller drops the future.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::access::{Permit, Read};
use crate::core::graph::pagerank::{PageRankError, PageRankOptions, pagerank_until};
use crate::core::graph::traverse::{
    Cancelled, Direction, EdgeRules, GraphPath, NoPath, PathOptions, Seed, TraversalHit,
    TraversalOptions, TraversalTelemetry, ViewOptions, WalkSummary, empty_telemetry, shortest_path,
    traverse_bounded, view_as_of_with,
};
use crate::core::graph::types::{Edge, Node, SUPERSEDES};
use crate::core::iso_instant;
use crate::core::ontology::GraphOntology;
use crate::store::port::StorageLike;

use super::MemoryService;
use super::clock::Clock;
use super::write::ensure_screened;
use crate::service::fault::Fault;
use crate::service::sanitize::{NeverStoreRule, screen_content};

pub const MAX_SEEDS: usize = 256;

pub const DEFAULT_TRAVERSE_MAX_HOPS: usize = 3;
pub const MAX_TRAVERSE_HOPS: usize = 32;
pub const DEFAULT_TRAVERSE_BEAM_WIDTH: usize = 16;
pub const MAX_TRAVERSE_BEAM_WIDTH: usize = 1_000;
pub const DEFAULT_TRAVERSE_MIN_SCORE: f64 = 0.01;
pub const DEFAULT_TRAVERSE_HOP_DECAY: f64 = 0.8;
pub const DEFAULT_TRAVERSE_MAX_NODES: usize = 200;
pub const MAX_TRAVERSE_NODES: usize = 10_000;
pub const DEFAULT_TRAVERSE_MAX_EDGES: usize = 2_000;
pub const MAX_TRAVERSE_EDGES: usize = 100_000;

pub const DEFAULT_PATH_MAX_HOPS: usize = 6;
pub const MAX_PATH_HOPS: usize = 64;
pub const DEFAULT_PATH_MAX_NODES: usize = 1_000;
pub const MAX_PATH_NODES: usize = 50_000;
pub const DEFAULT_PATH_MAX_EDGES: usize = 10_000;
pub const MAX_PATH_EDGES: usize = 200_000;

pub const DEFAULT_PAGERANK_DAMPING: f64 = 0.85;
pub const DEFAULT_PAGERANK_TOLERANCE: f64 = 1e-6;
pub const DEFAULT_PAGERANK_MAX_ITERS: usize = 100;
pub const MAX_PAGERANK_ITERS: usize = 1_000;
pub const DEFAULT_PAGERANK_MAX_NODES: usize = 10_000;
pub const MAX_PAGERANK_NODES: usize = 100_000;
pub const DEFAULT_PAGERANK_MAX_EDGES: usize = 100_000;
pub const MAX_PAGERANK_EDGES: usize = 1_000_000;
pub const MAX_PAGERANK_LIMIT: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphTraverseRequest {
    pub seeds: Vec<Seed>,
    pub edge_types: Option<BTreeSet<String>>,
    pub edge_weights: BTreeMap<String, f64>,
    pub direction: Direction,
    pub max_hops: Option<usize>,
    pub beam_width: Option<usize>,
    pub min_score: Option<f64>,
    pub hop_decay: Option<f64>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
    pub revision: Option<i64>,
    pub as_of_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphTraverseOutcome {
    pub graph: String,
    pub revision: i64,
    pub as_of: String,
    pub hits: Vec<TraversalHit>,
    pub telemetry: TraversalTelemetry,
    pub summary: WalkSummary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphPathRequest {
    pub from: String,
    pub to: String,
    pub edge_types: Option<BTreeSet<String>>,
    pub edge_weights: BTreeMap<String, f64>,
    pub direction: Direction,
    pub max_hops: Option<usize>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
    pub revision: Option<i64>,
    pub as_of_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphPathReason {
    Unreachable,
    BudgetSpent,
}

impl GraphPathReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::BudgetSpent => "budget_spent",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphPathOutcome {
    pub graph: String,
    pub revision: i64,
    pub as_of: String,
    pub path: Option<GraphPath>,
    pub reason: Option<GraphPathReason>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphPageRankRequest {
    pub seeds: Vec<Seed>,
    pub edge_types: Option<BTreeSet<String>>,
    pub edge_weights: BTreeMap<String, f64>,
    pub direction: Direction,
    pub damping: Option<f64>,
    pub tolerance: Option<f64>,
    pub max_iters: Option<usize>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
    pub limit: Option<usize>,
    pub revision: Option<i64>,
    pub as_of_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphPageRankScore {
    pub id: String,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphPageRankOutcome {
    pub graph: String,
    pub revision: i64,
    pub as_of: String,
    pub iterations: usize,
    pub converged: bool,
    pub scores: Vec<GraphPageRankScore>,
}

struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    disarmed: bool,
}

impl CancelOnDrop {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

fn bound_usize(
    field: &str,
    val: Option<usize>,
    min: usize,
    max: usize,
    default: usize,
) -> Result<usize, Fault> {
    let Some(v) = val else {
        return Ok(default);
    };
    if !(min..=max).contains(&v) {
        return Err(Fault::range(format!(
            "{field} must be between {min} and {max}, got {v}"
        )));
    }
    Ok(v)
}

fn validate_seeds(seeds: &[Seed]) -> Result<(), Fault> {
    if seeds.is_empty() {
        return Err(Fault::range("seeds must be a non-empty array"));
    }
    if seeds.len() > MAX_SEEDS {
        return Err(Fault::range(format!(
            "seeds exceeds maximum of {MAX_SEEDS}"
        )));
    }
    for s in seeds {
        if s.id.trim().is_empty() {
            return Err(Fault::range("seed id must be a non-empty string"));
        }
        if !(s.score.is_finite() && s.score > 0.0) {
            return Err(Fault::range(format!(
                "seed {} weight must be finite and greater than 0",
                s.id
            )));
        }
    }
    Ok(())
}

fn validate_edge_rules(
    edge_types: Option<&BTreeSet<String>>,
    edge_weights: &BTreeMap<String, f64>,
) -> Result<(), Fault> {
    if let Some(types) = edge_types {
        for t in types {
            if t.trim().is_empty() {
                return Err(Fault::range(
                    "edge_types elements must be non-empty strings",
                ));
            }
        }
    }
    for (k, w) in edge_weights {
        if k.trim().is_empty() {
            return Err(Fault::range("edge_weights keys must be non-empty strings"));
        }
        if !(w.is_finite() && *w >= 0.0) {
            return Err(Fault::range(format!(
                "edge weight for {k} must be finite and at least 0"
            )));
        }
    }
    Ok(())
}

fn screen_seeds(rules: &[NeverStoreRule], seeds: &[Seed]) -> Result<(), Fault> {
    for s in seeds {
        ensure_screened(screen_content(&s.id, rules))?;
    }
    Ok(())
}

fn screen_edge_rules(
    rules: &[NeverStoreRule],
    edge_types: Option<&BTreeSet<String>>,
    edge_weights: &BTreeMap<String, f64>,
) -> Result<(), Fault> {
    if let Some(types) = edge_types {
        for t in types {
            ensure_screened(screen_content(t, rules))?;
        }
    }
    for k in edge_weights.keys() {
        ensure_screened(screen_content(k, rules))?;
    }
    Ok(())
}

fn validate_as_of_ms(as_of_ms: Option<f64>, clock: &Clock) -> Result<(f64, String), Fault> {
    let ms = as_of_ms.unwrap_or_else(|| (clock.wall_ms)());
    if !ms.is_finite() {
        return Err(Fault::range("as_of must be a finite timestamp"));
    }
    let iso = iso_instant(ms).ok_or_else(|| Fault::range("as_of timestamp is out of range"))?;
    Ok((ms, iso))
}

async fn load_graph_snapshot<S: StorageLike>(
    storage: &S,
    revision: Option<i64>,
) -> Result<(i64, Vec<Node>, Vec<Edge>), Fault> {
    let rev_opt = storage.graph_revision().await?;
    let (query_rev, effective_rev) = match (rev_opt, revision) {
        (Some(cur), Some(req)) => {
            if req < 0 || req > cur {
                return Err(Fault::range(format!(
                    "revision {req} is out of range (current: {cur})"
                )));
            }
            (Some(req), req)
        }
        (Some(cur), None) => (Some(cur), cur),
        (None, Some(req)) => {
            if req < 0 {
                return Err(Fault::range(format!(
                    "revision must be non-negative, got {req}"
                )));
            }
            (Some(req), req)
        }
        (None, None) => (None, 0),
    };
    let (nodes, edges) =
        tokio::try_join!(storage.nodes_at(query_rev), storage.edges_at(query_rev))?;
    Ok((effective_rev, nodes, edges))
}

async fn run_blocking<T, F>(external_cancel: Option<Arc<AtomicBool>>, work: F) -> Result<T, Fault>
where
    T: Send + 'static,
    F: FnOnce(&dyn Fn() -> bool) -> Result<T, Fault> + Send + 'static,
{
    let local_cancel = Arc::new(AtomicBool::new(false));
    let mut guard = CancelOnDrop::new(Arc::clone(&local_cancel));
    let worker_local = Arc::clone(&local_cancel);
    let out = tokio::task::spawn_blocking(move || {
        let poll = || {
            worker_local.load(Ordering::Acquire)
                || external_cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
        };
        work(&poll)
    })
    .await
    .map_err(|e| Fault::internal(format!("graph computation failed: {e}")))?;
    guard.disarm();
    out
}

impl<S: StorageLike + 'static> MemoryService<S> {
    fn ontology_edge_defaults(&self) -> (BTreeMap<String, f64>, BTreeSet<String>) {
        let mut weights = BTreeMap::new();
        let mut timeless = BTreeSet::new();
        timeless.insert(SUPERSEDES.to_owned());

        if matches!(self.ontology_binding, GraphOntology::Unset) {
            for def in self.vocab.edges() {
                weights.insert(def.name.clone(), def.weight);
                if def.timeless {
                    timeless.insert(def.name.clone());
                }
            }
            return (weights, timeless);
        }

        for et in self.ontology.schema.edge_types().values() {
            if let Some(w) = et.weight {
                weights.insert(et.name.clone(), w);
            }
            if et.timeless == Some(true) {
                timeless.insert(et.name.clone());
            }
        }
        (weights, timeless)
    }

    /// Best-first bounded traversal from `req.seeds` over nodes and edges valid
    /// at `req.as_of_ms` (or current service time) and `req.revision` (or
    /// current revision).
    pub async fn traverse_graph(
        &self,
        p: Permit<'_, Read>,
        req: &GraphTraverseRequest,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<GraphTraverseOutcome, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        screen_seeds(&policy.never_store, &req.seeds)?;
        screen_edge_rules(
            &policy.never_store,
            req.edge_types.as_ref(),
            &req.edge_weights,
        )?;
        validate_seeds(&req.seeds)?;
        validate_edge_rules(req.edge_types.as_ref(), &req.edge_weights)?;

        let max_hops = bound_usize(
            "max_hops",
            req.max_hops,
            0,
            MAX_TRAVERSE_HOPS,
            DEFAULT_TRAVERSE_MAX_HOPS,
        )?;
        let beam_width = bound_usize(
            "beam_width",
            req.beam_width,
            1,
            MAX_TRAVERSE_BEAM_WIDTH,
            DEFAULT_TRAVERSE_BEAM_WIDTH,
        )?;
        let max_nodes = bound_usize(
            "max_nodes",
            req.max_nodes,
            1,
            MAX_TRAVERSE_NODES,
            DEFAULT_TRAVERSE_MAX_NODES,
        )?;
        let max_edges = bound_usize(
            "max_edges",
            req.max_edges,
            1,
            MAX_TRAVERSE_EDGES,
            DEFAULT_TRAVERSE_MAX_EDGES,
        )?;

        let min_score = req.min_score.unwrap_or(DEFAULT_TRAVERSE_MIN_SCORE);
        if !(min_score.is_finite() && min_score >= 0.0) {
            return Err(Fault::range("min_score must be finite and at least 0"));
        }
        let hop_decay = req.hop_decay.unwrap_or(DEFAULT_TRAVERSE_HOP_DECAY);
        if !(hop_decay.is_finite() && (0.0..=1.0).contains(&hop_decay)) {
            return Err(Fault::range("hop_decay must be finite and between 0 and 1"));
        }

        let (as_of_ms, as_of) = validate_as_of_ms(req.as_of_ms, &self.clock)?;
        let (revision, nodes, edges) = load_graph_snapshot(&*self.storage, req.revision).await?;
        let (default_weights, timeless_kinds) = self.ontology_edge_defaults();
        let rules = EdgeRules {
            types: req.edge_types.clone(),
            weights: req.edge_weights.clone(),
        };
        let direction = req.direction;
        let seeds = req.seeds.clone();
        let opts = TraversalOptions {
            max_hops: i64::try_from(max_hops).unwrap_or(i64::MAX),
            beam_width,
            min_score,
            max_nodes,
            hop_decay,
            as_of_ms,
        };
        let graph_name = self.graph().as_str().to_owned();

        run_blocking(cancel, move |poll| {
            let view_opts = ViewOptions {
                as_of_ms,
                rules: &rules,
                direction,
                default_weights: Some(&default_weights),
                timeless_kinds: Some(&timeless_kinds),
            };
            let view = view_as_of_with(&nodes, &edges, &view_opts, poll)
                .map_err(|Cancelled| Fault::unavailable("traversal was cancelled"))?;
            let active_seeds: Vec<Seed> = seeds
                .into_iter()
                .filter(|s| view.nodes.contains_key(&s.id))
                .collect();
            let mut telemetry = empty_telemetry();
            let (hits, summary) = traverse_bounded(
                &view,
                &active_seeds,
                &opts,
                &rules,
                Some(max_edges),
                Some(&mut telemetry),
                poll,
            )
            .map_err(|Cancelled| Fault::unavailable("traversal was cancelled"))?;
            Ok(GraphTraverseOutcome {
                graph: graph_name,
                revision,
                as_of,
                hits,
                telemetry,
                summary,
            })
        })
        .await
    }

    /// Shortest path discovery from `req.from` to `req.to` (fewest edges, then
    /// strongest weight product) over nodes and edges valid at `req.as_of_ms`
    /// and `req.revision`.
    pub async fn shortest_path_graph(
        &self,
        p: Permit<'_, Read>,
        req: &GraphPathRequest,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<GraphPathOutcome, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(&req.from, &policy.never_store))?;
        ensure_screened(screen_content(&req.to, &policy.never_store))?;
        screen_edge_rules(
            &policy.never_store,
            req.edge_types.as_ref(),
            &req.edge_weights,
        )?;
        let from = req.from.trim();
        let to = req.to.trim();
        if from.is_empty() {
            return Err(Fault::range("from must be a non-empty string"));
        }
        if to.is_empty() {
            return Err(Fault::range("to must be a non-empty string"));
        }
        validate_edge_rules(req.edge_types.as_ref(), &req.edge_weights)?;

        let max_hops = bound_usize(
            "max_hops",
            req.max_hops,
            0,
            MAX_PATH_HOPS,
            DEFAULT_PATH_MAX_HOPS,
        )?;
        let max_nodes = bound_usize(
            "max_nodes",
            req.max_nodes,
            1,
            MAX_PATH_NODES,
            DEFAULT_PATH_MAX_NODES,
        )?;
        let max_edges = bound_usize(
            "max_edges",
            req.max_edges,
            1,
            MAX_PATH_EDGES,
            DEFAULT_PATH_MAX_EDGES,
        )?;

        let (as_of_ms, as_of) = validate_as_of_ms(req.as_of_ms, &self.clock)?;
        let (revision, nodes, edges) = load_graph_snapshot(&*self.storage, req.revision).await?;
        let (default_weights, timeless_kinds) = self.ontology_edge_defaults();
        let rules = EdgeRules {
            types: req.edge_types.clone(),
            weights: req.edge_weights.clone(),
        };
        let direction = req.direction;
        let from = from.to_owned();
        let to = to.to_owned();
        let opts = PathOptions {
            max_hops,
            max_nodes,
            max_edges,
            as_of_ms,
        };
        let graph_name = self.graph().as_str().to_owned();

        run_blocking(cancel, move |poll| {
            let view_opts = ViewOptions {
                as_of_ms,
                rules: &rules,
                direction,
                default_weights: Some(&default_weights),
                timeless_kinds: Some(&timeless_kinds),
            };
            let view = view_as_of_with(&nodes, &edges, &view_opts, poll)
                .map_err(|Cancelled| Fault::unavailable("shortest path search was cancelled"))?;
            if !view.nodes.contains_key(&from) {
                return Err(Fault::not_found(format!(
                    "node {from} not found in graph {graph_name}"
                )));
            }
            if !view.nodes.contains_key(&to) {
                return Err(Fault::not_found(format!(
                    "node {to} not found in graph {graph_name}"
                )));
            }
            match shortest_path(&view, &from, &to, &opts, &rules, poll) {
                Ok(path) => {
                    if !path.score.is_finite() {
                        return Err(Fault::range("path score overflowed finite range"));
                    }
                    Ok(GraphPathOutcome {
                        graph: graph_name,
                        revision,
                        as_of,
                        path: Some(path),
                        reason: None,
                    })
                }
                Err(NoPath::Unreachable) => Ok(GraphPathOutcome {
                    graph: graph_name,
                    revision,
                    as_of,
                    path: None,
                    reason: Some(GraphPathReason::Unreachable),
                }),
                Err(NoPath::BudgetSpent) => Ok(GraphPathOutcome {
                    graph: graph_name,
                    revision,
                    as_of,
                    path: None,
                    reason: Some(GraphPathReason::BudgetSpent),
                }),
                Err(NoPath::Cancelled) => {
                    Err(Fault::unavailable("shortest path search was cancelled"))
                }
            }
        })
        .await
    }

    /// Personalized PageRank from `req.seeds` over nodes and edges valid at
    /// `req.as_of_ms` and `req.revision`.
    pub async fn pagerank_graph(
        &self,
        p: Permit<'_, Read>,
        req: &GraphPageRankRequest,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<GraphPageRankOutcome, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        screen_seeds(&policy.never_store, &req.seeds)?;
        screen_edge_rules(
            &policy.never_store,
            req.edge_types.as_ref(),
            &req.edge_weights,
        )?;
        validate_seeds(&req.seeds)?;
        validate_edge_rules(req.edge_types.as_ref(), &req.edge_weights)?;

        let max_iters = bound_usize(
            "max_iters",
            req.max_iters,
            0,
            MAX_PAGERANK_ITERS,
            DEFAULT_PAGERANK_MAX_ITERS,
        )?;
        let max_nodes = bound_usize(
            "max_nodes",
            req.max_nodes,
            1,
            MAX_PAGERANK_NODES,
            DEFAULT_PAGERANK_MAX_NODES,
        )?;
        let max_edges = bound_usize(
            "max_edges",
            req.max_edges,
            1,
            MAX_PAGERANK_EDGES,
            DEFAULT_PAGERANK_MAX_EDGES,
        )?;
        let limit = match req.limit {
            None => None,
            Some(v) => Some(bound_usize(
                "limit",
                Some(v),
                1,
                MAX_PAGERANK_LIMIT,
                MAX_PAGERANK_LIMIT,
            )?),
        };
        let damping = req.damping.unwrap_or(DEFAULT_PAGERANK_DAMPING);
        if !(damping.is_finite() && (0.0..1.0).contains(&damping)) {
            return Err(Fault::range("damping must be at least 0 and below 1"));
        }
        let tolerance = req.tolerance.unwrap_or(DEFAULT_PAGERANK_TOLERANCE);
        if !(tolerance.is_finite() && tolerance >= 0.0) {
            return Err(Fault::range("tolerance must be finite and at least 0"));
        }

        let (as_of_ms, as_of) = validate_as_of_ms(req.as_of_ms, &self.clock)?;
        let (revision, nodes, edges) = load_graph_snapshot(&*self.storage, req.revision).await?;
        let (mut merged_weights, timeless_kinds) = self.ontology_edge_defaults();
        for (k, w) in &req.edge_weights {
            merged_weights.insert(k.clone(), *w);
        }
        let rules = EdgeRules {
            types: req.edge_types.clone(),
            weights: req.edge_weights.clone(),
        };
        let direction = req.direction;
        let seeds = req.seeds.clone();
        let opts = PageRankOptions {
            damping,
            tolerance,
            max_iters,
            max_nodes,
            max_edges,
            edge_weights: merged_weights,
        };
        let graph_name = self.graph().as_str().to_owned();

        run_blocking(cancel, move |poll| {
            let view_opts = ViewOptions {
                as_of_ms,
                rules: &rules,
                direction,
                default_weights: None,
                timeless_kinds: Some(&timeless_kinds),
            };
            let view = view_as_of_with(&nodes, &edges, &view_opts, poll)
                .map_err(|Cancelled| Fault::unavailable("pagerank run was cancelled"))?;
            let pr = pagerank_until(&view, &seeds, &opts, poll).map_err(|err| match err {
                PageRankError::Cancelled => Fault::unavailable("pagerank run was cancelled"),
                PageRankError::UnknownSeed(id) => Fault::not_found(format!(
                    "seed {id} is not a valid node of graph {graph_name}"
                )),
                other => Fault::range(other.to_string()),
            })?;
            let mut scores: Vec<GraphPageRankScore> = pr
                .scores
                .into_iter()
                .map(|(id, score)| GraphPageRankScore { id, score })
                .collect();
            scores.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
            if let Some(cap) = limit {
                scores.truncate(cap);
            }
            Ok(GraphPageRankOutcome {
                graph: graph_name,
                revision,
                as_of,
                iterations: pr.iterations,
                converged: pr.converged,
                scores,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn dropping_run_blocking_future_triggers_cooperative_cancellation() {
        let entered = Arc::new(Notify::new());
        let observed_cancel = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(Notify::new());

        let entered_w = Arc::clone(&entered);
        let observed_w = Arc::clone(&observed_cancel);
        let finished_w = Arc::clone(&finished);

        let fut = run_blocking(None, move |poll| {
            entered_w.notify_one();
            while !poll() {
                std::thread::yield_now();
            }
            observed_w.store(true, Ordering::Release);
            finished_w.notify_one();
            Err::<(), Fault>(Fault::unavailable("cancelled"))
        });

        let task = tokio::spawn(fut);
        entered.notified().await;
        task.abort();
        let _ = task.await;

        tokio::time::timeout(std::time::Duration::from_secs(2), finished.notified())
            .await
            .unwrap_or_else(|_| panic!("worker did not observe cooperative cancellation"));
        assert!(observed_cancel.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn external_cancel_flag_stops_run_blocking() {
        let flag = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(Notify::new());
        let entered_w = Arc::clone(&entered);

        let task = tokio::spawn(run_blocking(Some(Arc::clone(&flag)), move |poll| {
            entered_w.notify_one();
            while !poll() {
                std::thread::yield_now();
            }
            Err::<(), Fault>(Fault::unavailable("cancelled"))
        }));

        entered.notified().await;
        flag.store(true, Ordering::Release);
        let res = task.await.unwrap_or_else(|e| panic!("{e}"));
        assert!(res.is_err());
    }
}
