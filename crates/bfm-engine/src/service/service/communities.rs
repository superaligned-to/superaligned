//! Derived community detection runs pinned to a graph revision.
//!
//! Runs are keyed by `(graph, revision, projection, parameters, seed)` so
//! repeated requests return the stored result without recomputing. Nothing is
//! ever written to canonical `nodes` or `edges`. Each graph enforces its own
//! concurrency and storage quotas and supports cooperative cancellation around
//! `spawn_blocking` / Leiden.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::core::access::{Permit, Read, Write};
use crate::core::graph::community::{
    CommunityEvolution, CommunityParameters, community_run_id, community_run_key,
    evolve_communities,
};
use crate::core::graph::leiden::{LeidenError, WeightedEdge, WeightedGraph, leiden_until};
use crate::core::graph_projection::ProjectionDefinition;
use crate::core::search::community::CommunityMap;
use crate::store::port::{
    CommunityMemberFilter, NewCommunityRun, StorageLike, StoredCommunityLevel,
    StoredCommunityMember, StoredCommunityRun,
};

use super::MemoryService;
use crate::service::fault::{Fault, ServiceCode};

const DEFAULT_MAX_CONCURRENT_RUNS: usize = 2;
const DEFAULT_MAX_STORED_RUNS: usize = 64;
const DEFAULT_MAX_STORED_MEMBERSHIPS: usize = 500_000;
const MAX_LEIDEN_ITERATIONS: usize = 256;
const MAX_LEIDEN_NODES: usize = 100_000;
const MAX_LEIDEN_EDGES: usize = 1_000_000;
const DEFAULT_LIST_RUNS_LIMIT: i64 = 50;
const MAX_LIST_RUNS_LIMIT: i64 = 500;
const MAX_MEMBERS_LIMIT: i64 = 10_000;

/// Per-graph concurrency and storage quotas for derived community runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommunityQuotas {
    pub max_concurrent_runs: usize,
    pub max_stored_runs: usize,
    pub max_stored_memberships: usize,
}

impl Default for CommunityQuotas {
    fn default() -> Self {
        Self {
            max_concurrent_runs: DEFAULT_MAX_CONCURRENT_RUNS,
            max_stored_runs: DEFAULT_MAX_STORED_RUNS,
            max_stored_memberships: DEFAULT_MAX_STORED_MEMBERSHIPS,
        }
    }
}

/// Per-graph runtime tracking active community runs and quotas.
pub(crate) struct CommunityRuntime {
    quotas: RwLock<CommunityQuotas>,
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl CommunityRuntime {
    pub(crate) fn new() -> Self {
        Self {
            quotas: RwLock::new(CommunityQuotas::default()),
            active: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn quotas(&self) -> CommunityQuotas {
        self.quotas
            .read()
            .map(|g| *g)
            .unwrap_or_else(|e| *e.into_inner())
    }

    pub(crate) fn set_quotas(&self, quotas: CommunityQuotas) {
        if let Ok(mut g) = self.quotas.write() {
            *g = quotas;
        }
    }

    pub(crate) fn cancel(&self, run_id: &str) -> bool {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = guard.get(run_id) {
            flag.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn acquire(
        self: &Arc<Self>,
        graph: &str,
        run_id: String,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<RunGuard, Fault> {
        let max_concurrent = self.quotas().max_concurrent_runs;
        let flag = external_cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= max_concurrent && !guard.contains_key(&run_id) {
            return Err(Fault::service(
                ServiceCode::RateLimited,
                format!("graph {graph} reached concurrent community run quota ({max_concurrent})"),
            ));
        }
        let tracked = guard
            .entry(run_id.clone())
            .or_insert_with(|| Arc::clone(&flag))
            .clone();
        Ok(RunGuard {
            runtime: Arc::clone(self),
            run_id,
            flag: tracked,
            disarmed: false,
        })
    }
}

struct RunGuard {
    runtime: Arc<CommunityRuntime>,
    run_id: String,
    flag: Arc<AtomicBool>,
    disarmed: bool,
}

impl RunGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Release);
        }
        let mut guard = self
            .runtime
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.run_id);
    }
}

/// Request to execute or look up a derived community run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommunityRunRequest {
    pub revision: Option<i64>,
    pub projection: Option<String>,
    pub projection_version: Option<i64>,
    pub resolution: Option<f64>,
    pub max_iterations: Option<usize>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
    pub seed: Option<u64>,
}

/// Result of creating or hitting a cached derived community run.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityRunOutcome {
    pub graph: String,
    pub run: StoredCommunityRun,
    pub levels: Vec<StoredCommunityLevel>,
    pub created: bool,
}

/// Summary of one community at one hierarchy level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunitySummary {
    pub community_id: i32,
    pub size: usize,
    pub parent_community_id: Option<i32>,
}

/// Detailed hierarchy level with per-community sizes and parent links.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityLevelDetail {
    pub level: i32,
    pub community_count: i32,
    pub modularity: f64,
    pub communities: Vec<CommunitySummary>,
}

/// Filter parameters for querying memberships of a stored run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommunityMembersRequest {
    pub level: Option<i32>,
    pub community_id: Option<i32>,
    pub node_id: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// Response for membership queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityMembersOutcome {
    pub graph: String,
    pub run_id: String,
    pub revision: i64,
    pub level: Option<i32>,
    pub members: Vec<StoredCommunityMember>,
}

/// Request to compare two community runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityEvolutionRequest {
    pub from_run_id: String,
    pub to_run_id: String,
    pub from_level: Option<i32>,
    pub to_level: Option<i32>,
}

/// Reference to one side of an evolution comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvolutionRunRef {
    pub run_id: String,
    pub revision: i64,
    pub level: i32,
    pub community_count: usize,
    pub node_count: usize,
}

/// Evolution comparison between two stored community runs.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityEvolutionOutcome {
    pub graph: String,
    pub from: EvolutionRunRef,
    pub to: EvolutionRunRef,
    pub evolution: CommunityEvolution,
}

fn validate_params(req: &CommunityRunRequest) -> Result<CommunityParameters, Fault> {
    let defaults = CommunityParameters::default();
    let resolution = req.resolution.unwrap_or(defaults.resolution);
    if !(resolution.is_finite() && resolution >= 0.0) {
        return Err(Fault::range(format!(
            "resolution must be finite and non-negative, got {resolution}"
        )));
    }
    let max_iterations = req.max_iterations.unwrap_or(defaults.max_iterations);
    if max_iterations > MAX_LEIDEN_ITERATIONS {
        return Err(Fault::range(format!(
            "max_iterations must be at most {MAX_LEIDEN_ITERATIONS}, got {max_iterations}"
        )));
    }
    let max_nodes = req.max_nodes.unwrap_or(defaults.max_nodes);
    if !(1..=MAX_LEIDEN_NODES).contains(&max_nodes) {
        return Err(Fault::range(format!(
            "max_nodes must be between 1 and {MAX_LEIDEN_NODES}, got {max_nodes}"
        )));
    }
    let max_edges = req.max_edges.unwrap_or(defaults.max_edges);
    if !(1..=MAX_LEIDEN_EDGES).contains(&max_edges) {
        return Err(Fault::range(format!(
            "max_edges must be between 1 and {MAX_LEIDEN_EDGES}, got {max_edges}"
        )));
    }
    Ok(CommunityParameters {
        resolution,
        max_iterations,
        max_nodes,
        max_edges,
    }
    .normalized())
}

fn run_not_found(run_id: &str) -> Fault {
    Fault::not_found(format!("community run {run_id} does not exist"))
}

fn map_leiden_err(err: LeidenError) -> Fault {
    match err {
        LeidenError::Cancelled => Fault::unavailable("community run cancelled"),
        LeidenError::TooManyNodes { .. } | LeidenError::TooManyEdges { .. } => {
            Fault::service(ServiceCode::TooLarge, err.to_string())
        }
        LeidenError::BadWeight { .. }
        | LeidenError::UnknownNode { .. }
        | LeidenError::BadResolution { .. } => Fault::bad_request(err.to_string()),
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Returns the active community quotas for this graph.
    #[must_use]
    pub fn community_quotas(&self) -> CommunityQuotas {
        self.communities.quotas()
    }

    /// Updates the concurrency and storage quotas for derived community runs
    /// on this graph.
    pub fn set_community_quotas(&self, quotas: CommunityQuotas) {
        self.communities.set_quotas(quotas);
    }

    /// Executes a derived community run keyed by
    /// `(graph, revision, projection, parameters, seed)`. Returns the stored
    /// run immediately without recomputing if the key already exists.
    pub async fn run_communities(
        &self,
        read: Permit<'_, Read>,
        req: CommunityRunRequest,
    ) -> Result<CommunityRunOutcome, Fault> {
        self.run_communities_with_cancel(read, req, None).await
    }

    /// Same as [`Self::run_communities`], with an optional external
    /// cancellation flag for cooperative cancellation.
    pub async fn run_communities_with_cancel(
        &self,
        read: Permit<'_, Read>,
        req: CommunityRunRequest,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<CommunityRunOutcome, Fault> {
        self.check_graph(read)?;
        let params = validate_params(&req)?;
        let seed = req.seed.unwrap_or(0);

        if req.projection.is_none() && req.projection_version.is_some() {
            return Err(Fault::range("projection_version requires projection"));
        }
        if let Some(rev) = req.revision
            && rev < 0
        {
            return Err(Fault::range(format!(
                "revision must be non-negative, got {rev}"
            )));
        }

        // Resolve revision.
        let current = self.storage().graph_revision().await?.unwrap_or(0);
        let revision = req.revision.unwrap_or(current);
        if revision > current {
            return Err(Fault::bad_request(format!(
                "revision {revision} is ahead of the graph, which is at {current}"
            )));
        }

        // Resolve optional named projection (pinned to its exact version).
        let pinned_projection = match req.projection.as_deref() {
            Some(name) => {
                let stored = self
                    .get_projection(read, name, req.projection_version)
                    .await?;
                if stored.deleted {
                    return Err(Fault::not_found(format!(
                        "projection {} does not exist",
                        stored.name
                    )));
                }
                let def =
                    ProjectionDefinition::parse(&stored.definition).map_err(Fault::internal)?;
                Some((stored, def))
            }
            None => None,
        };

        let proj_key = pinned_projection
            .as_ref()
            .map(|(p, _)| (p.name.as_str(), p.version));
        let run_key = community_run_key(self.graph().as_str(), revision, proj_key, &params, seed);
        let run_id = community_run_id(&run_key);

        // Idempotent lookup: return stored run without recomputing or taking a slot.
        if let Some(existing) = self.storage().get_community_run_by_key(&run_key).await? {
            let levels = self.storage().get_community_levels(&existing.id).await?;
            return Ok(CommunityRunOutcome {
                graph: self.graph().as_str().to_owned(),
                run: existing,
                levels,
                created: false,
            });
        }

        // Enforce storage quota before doing compute.
        let quotas = self.communities.quotas();
        let usage = self.storage().community_storage_usage().await?;
        if usage.runs as usize >= quotas.max_stored_runs {
            return Err(Fault::service(
                ServiceCode::TooLarge,
                format!(
                    "graph {} reached stored community run quota ({})",
                    self.graph(),
                    quotas.max_stored_runs
                ),
            ));
        }
        if usage.memberships as usize >= quotas.max_stored_memberships {
            return Err(Fault::service(
                ServiceCode::TooLarge,
                format!(
                    "graph {} reached stored community membership quota ({})",
                    self.graph(),
                    quotas.max_stored_memberships
                ),
            ));
        }

        // Acquire per-graph concurrency slot with RAII cancellation on drop.
        let mut guard =
            self.communities
                .acquire(self.graph().as_str(), run_id.clone(), external_cancel)?;
        let cancel_flag = Arc::clone(&guard.flag);
        if cancel_flag.load(Ordering::Acquire) {
            return Err(Fault::unavailable("community run cancelled"));
        }

        // Build WeightedGraph from pinned revision (and optional projection).
        let nodes = self.storage().nodes_at(Some(revision)).await?;
        let edges = self.storage().edges_at(Some(revision)).await?;
        if cancel_flag.load(Ordering::Acquire) {
            return Err(Fault::unavailable("community run cancelled"));
        }

        let weighted_graph = match &pinned_projection {
            Some((_, def)) => {
                let sub = def.resolve(&nodes, &edges);
                WeightedGraph {
                    nodes: sub.nodes.into_iter().map(|n| n.id).collect(),
                    edges: sub
                        .edges
                        .into_iter()
                        .map(|e| WeightedEdge {
                            from: e.from,
                            to: e.to,
                            weight: e.weight,
                        })
                        .collect(),
                }
            }
            None => {
                let node_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
                let w_edges: Vec<WeightedEdge> = edges
                    .iter()
                    .filter(|e| node_ids.contains(&e.from) && node_ids.contains(&e.to))
                    .map(|e| WeightedEdge {
                        from: e.from.clone(),
                        to: e.to.clone(),
                        weight: 1.0,
                    })
                    .collect();
                WeightedGraph {
                    nodes: node_ids.into_iter().collect(),
                    edges: w_edges,
                }
            }
        };

        let edge_count = weighted_graph.edges.len();
        let leiden_opts = params.to_leiden_options(seed);
        let flag_bg = Arc::clone(&cancel_flag);
        let communities = tokio::task::spawn_blocking(move || {
            leiden_until(&weighted_graph, &leiden_opts, &flag_bg)
        })
        .await
        .map_err(|e| Fault::internal(format!("community task join failed: {e}")))?
        .map_err(map_leiden_err)?;

        if cancel_flag.load(Ordering::Acquire) {
            return Err(Fault::unavailable("community run cancelled"));
        }

        let new_memberships = communities.nodes.len() * communities.levels.len();
        if usage.memberships as usize + new_memberships > quotas.max_stored_memberships {
            return Err(Fault::service(
                ServiceCode::TooLarge,
                format!(
                    "community run would exceed stored membership quota ({}) for graph {}",
                    quotas.max_stored_memberships,
                    self.graph()
                ),
            ));
        }

        let levels: Vec<StoredCommunityLevel> = communities
            .levels
            .iter()
            .enumerate()
            .map(|(idx, lvl)| StoredCommunityLevel {
                level: idx as i32,
                community_count: lvl.communities as i32,
                modularity: lvl.modularity,
            })
            .collect();

        let mut members = Vec::with_capacity(new_memberships);
        for (lvl_idx, lvl) in communities.levels.iter().enumerate() {
            for (node_idx, &comm_id) in lvl.membership.iter().enumerate() {
                members.push(StoredCommunityMember {
                    level: lvl_idx as i32,
                    node_id: communities.nodes[node_idx].clone(),
                    community_id: comm_id as i32,
                });
            }
        }

        let actor = read.actor().origin().principal;
        let new_run = NewCommunityRun {
            id: run_id,
            run_key,
            revision,
            projection_name: pinned_projection.as_ref().map(|(p, _)| p.name.clone()),
            projection_version: pinned_projection.as_ref().map(|(p, _)| p.version),
            parameters: params.to_value(),
            seed,
            node_count: communities.nodes.len() as i32,
            edge_count: edge_count as i32,
            level_count: levels.len() as i32,
            capped: communities.capped,
            created_by: Some(actor),
            levels: levels.clone(),
            members,
        };

        let (stored, created) = self.storage().save_community_run(&new_run).await?;
        let final_levels = if created {
            levels
        } else {
            self.storage().get_community_levels(&stored.id).await?
        };
        guard.disarm();
        Ok(CommunityRunOutcome {
            graph: self.graph().as_str().to_owned(),
            run: stored,
            levels: final_levels,
            created,
        })
    }

    /// Signals cancellation for an in-flight community run on this graph.
    pub fn cancel_community_run(
        &self,
        read: Permit<'_, Read>,
        run_id: &str,
    ) -> Result<bool, Fault> {
        self.check_graph(read)?;
        Ok(self.communities.cancel(run_id))
    }

    /// Lists stored community runs for this graph, newest first.
    pub async fn list_community_runs(
        &self,
        read: Permit<'_, Read>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> Result<Vec<StoredCommunityRun>, Fault> {
        self.check_graph(read)?;
        let limit = limit.unwrap_or(DEFAULT_LIST_RUNS_LIMIT);
        if !(1..=MAX_LIST_RUNS_LIMIT).contains(&limit) {
            return Err(Fault::range(format!(
                "limit must be between 1 and {MAX_LIST_RUNS_LIMIT}, got {limit}"
            )));
        }
        let offset = offset.unwrap_or(0);
        if offset < 0 {
            return Err(Fault::range(format!(
                "offset must be non-negative, got {offset}"
            )));
        }
        Ok(self.storage().list_community_runs(limit, offset).await?)
    }

    /// Gets one stored community run and its level summaries.
    pub async fn get_community_run(
        &self,
        read: Permit<'_, Read>,
        run_id: &str,
    ) -> Result<(StoredCommunityRun, Vec<StoredCommunityLevel>), Fault> {
        self.check_graph(read)?;
        let run = self
            .storage()
            .get_community_run(run_id)
            .await?
            .ok_or_else(|| run_not_found(run_id))?;
        let levels = self.storage().get_community_levels(&run.id).await?;
        Ok((run, levels))
    }

    /// Deletes a stored community run and its cascaded levels/memberships.
    pub async fn delete_community_run(
        &self,
        write: Permit<'_, Write>,
        run_id: &str,
    ) -> Result<bool, Fault> {
        self.check_graph(write)?;
        Ok(self.storage().delete_community_run(run_id).await?)
    }

    /// Returns hierarchy levels of a stored run with per-community sizes and
    /// parent community links across adjacent levels.
    pub async fn get_community_levels(
        &self,
        read: Permit<'_, Read>,
        run_id: &str,
    ) -> Result<(StoredCommunityRun, Vec<CommunityLevelDetail>), Fault> {
        self.check_graph(read)?;
        let run = self
            .storage()
            .get_community_run(run_id)
            .await?
            .ok_or_else(|| run_not_found(run_id))?;
        let levels = self.storage().get_community_levels(&run.id).await?;
        let all_members = self
            .storage()
            .get_community_members(&run.id, &CommunityMemberFilter::default())
            .await?;

        // Build per-level node -> community map and community sizes.
        let mut by_level: BTreeMap<i32, BTreeMap<i32, Vec<&str>>> = BTreeMap::new();
        let mut node_at_level: HashMap<(i32, &str), i32> = HashMap::new();
        for m in &all_members {
            by_level
                .entry(m.level)
                .or_default()
                .entry(m.community_id)
                .or_default()
                .push(m.node_id.as_str());
            node_at_level.insert((m.level, m.node_id.as_str()), m.community_id);
        }

        let mut details = Vec::with_capacity(levels.len());
        for lvl in levels {
            let mut summaries = Vec::new();
            if let Some(comms) = by_level.get(&lvl.level) {
                for (&comm_id, nodes) in comms {
                    let parent_community_id = nodes
                        .first()
                        .and_then(|nid| node_at_level.get(&(lvl.level + 1, *nid)).copied());
                    summaries.push(CommunitySummary {
                        community_id: comm_id,
                        size: nodes.len(),
                        parent_community_id,
                    });
                }
            }
            details.push(CommunityLevelDetail {
                level: lvl.level,
                community_count: lvl.community_count,
                modularity: lvl.modularity,
                communities: summaries,
            });
        }
        Ok((run, details))
    }

    /// Queries node-to-community memberships for a stored run.
    pub async fn get_community_members(
        &self,
        read: Permit<'_, Read>,
        run_id: &str,
        req: CommunityMembersRequest,
    ) -> Result<CommunityMembersOutcome, Fault> {
        self.check_graph(read)?;
        let run = self
            .storage()
            .get_community_run(run_id)
            .await?
            .ok_or_else(|| run_not_found(run_id))?;

        let resolved_level = match req.level {
            Some(lvl) => {
                if lvl < 0 || lvl >= run.level_count {
                    return Err(Fault::range(format!(
                        "level {lvl} out of range for run {} (0..{})",
                        run.id, run.level_count
                    )));
                }
                Some(lvl)
            }
            None if req.node_id.is_some() => None,
            None => (run.level_count > 0).then_some(run.level_count - 1),
        };
        if let Some(cid) = req.community_id
            && cid < 0
        {
            return Err(Fault::range(format!(
                "community must be non-negative, got {cid}"
            )));
        }
        if let Some(limit) = req.limit
            && !(1..=MAX_MEMBERS_LIMIT).contains(&limit)
        {
            return Err(Fault::range(format!(
                "limit must be between 1 and {MAX_MEMBERS_LIMIT}, got {limit}"
            )));
        }
        if let Some(offset) = req.offset
            && offset < 0
        {
            return Err(Fault::range(format!(
                "offset must be non-negative, got {offset}"
            )));
        }

        let filter = CommunityMemberFilter {
            level: resolved_level,
            community_id: req.community_id,
            node_id: req.node_id,
            limit: req.limit,
            offset: req.offset,
        };
        let members = self
            .storage()
            .get_community_members(&run.id, &filter)
            .await?;
        Ok(CommunityMembersOutcome {
            graph: self.graph().as_str().to_owned(),
            run_id: run.id,
            revision: run.revision,
            level: resolved_level,
            members,
        })
    }

    /// Compares two stored community runs and reports node additions/removals,
    /// pairwise community overlaps, and structural evolution events.
    pub async fn community_evolution(
        &self,
        read: Permit<'_, Read>,
        req: CommunityEvolutionRequest,
    ) -> Result<CommunityEvolutionOutcome, Fault> {
        self.check_graph(read)?;
        let from_run = self
            .storage()
            .get_community_run(&req.from_run_id)
            .await?
            .ok_or_else(|| run_not_found(&req.from_run_id))?;
        let to_run = self
            .storage()
            .get_community_run(&req.to_run_id)
            .await?
            .ok_or_else(|| run_not_found(&req.to_run_id))?;

        let from_level = resolve_evolution_level(&from_run, req.from_level, "from_level")?;
        let to_level = resolve_evolution_level(&to_run, req.to_level, "to_level")?;

        let from_members = self
            .storage()
            .get_community_members(
                &from_run.id,
                &CommunityMemberFilter {
                    level: Some(from_level),
                    ..CommunityMemberFilter::default()
                },
            )
            .await?;
        let to_members = self
            .storage()
            .get_community_members(
                &to_run.id,
                &CommunityMemberFilter {
                    level: Some(to_level),
                    ..CommunityMemberFilter::default()
                },
            )
            .await?;

        let from_pairs: Vec<(String, usize)> = from_members
            .iter()
            .map(|m| (m.node_id.clone(), m.community_id as usize))
            .collect();
        let to_pairs: Vec<(String, usize)> = to_members
            .iter()
            .map(|m| (m.node_id.clone(), m.community_id as usize))
            .collect();

        let from_comm_count: BTreeSet<i32> = from_members.iter().map(|m| m.community_id).collect();
        let to_comm_count: BTreeSet<i32> = to_members.iter().map(|m| m.community_id).collect();

        let evolution = evolve_communities(&from_pairs, &to_pairs);
        Ok(CommunityEvolutionOutcome {
            graph: self.graph().as_str().to_owned(),
            from: EvolutionRunRef {
                run_id: from_run.id,
                revision: from_run.revision,
                level: from_level,
                community_count: from_comm_count.len(),
                node_count: from_members.len(),
            },
            to: EvolutionRunRef {
                run_id: to_run.id,
                revision: to_run.revision,
                level: to_level,
                community_count: to_comm_count.len(),
                node_count: to_members.len(),
            },
            evolution,
        })
    }

    /// Loads the stored `(node_id <-> community_id)` partition for `(run_id, level)`
    /// in this graph, returning 404 when either the run or level does not exist.
    pub(crate) async fn load_community_map(
        &self,
        run_id: &str,
        level: i32,
    ) -> Result<CommunityMap, Fault> {
        let trimmed = run_id.trim();
        if trimmed.is_empty() {
            return Err(Fault::range("community.run_id must be a non-empty string"));
        }
        if level < 0 {
            return Err(Fault::range(
                "community.level must be a non-negative integer",
            ));
        }
        let run = self
            .storage
            .get_community_run(trimmed)
            .await?
            .ok_or_else(|| run_not_found(trimmed))?;
        let levels = self.storage.get_community_levels(&run.id).await?;
        if !levels.iter().any(|l| l.level == level) {
            return Err(Fault::not_found(format!(
                "community run {} has no level {level}",
                run.id
            )));
        }
        let members = self
            .storage
            .get_community_members(
                &run.id,
                &CommunityMemberFilter {
                    level: Some(level),
                    ..CommunityMemberFilter::default()
                },
            )
            .await?;
        Ok(CommunityMap::from_members(
            members.into_iter().map(|m| (m.node_id, m.community_id)),
        ))
    }
}

fn resolve_evolution_level(
    run: &StoredCommunityRun,
    requested: Option<i32>,
    field: &str,
) -> Result<i32, Fault> {
    if run.level_count <= 0 {
        return Err(Fault::bad_request(format!(
            "community run {} has no levels",
            run.id
        )));
    }
    let level = requested.unwrap_or(run.level_count - 1);
    if level < 0 || level >= run.level_count {
        return Err(Fault::range(format!(
            "{field} {level} out of range for run {} (0..{})",
            run.id, run.level_count
        )));
    }
    Ok(level)
}
