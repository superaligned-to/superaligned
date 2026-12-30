use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::alias::{
    DEFAULT_GRAPH_NAME, cloud_graph_alias, is_custom_ontology_graph, is_system_ontology_graph,
    normalize_cloud_ontology_binding, pinned_ontology_graph_name,
};
use crate::checkpoint::{
    CHECKPOINT_VERSION, GraphCheckpoint, MigrationCheckpoint, find_latest_incomplete_checkpoint,
    load_checkpoint, save_checkpoint,
};
use crate::error::MigrateError;
use crate::events::{GraphExecutionStats, GraphPlanSummary, MigrateEvent, MigratePhase};
use crate::hash::operations_hash;
use crate::http::{EndpointConfig, MigrateHttpClient, RetryPolicy, validate_endpoint_url};
use crate::ops::{
    MAX_BATCH_BYTES, PreparedGraphData, SnapshotFilter, build_add_edge_op, build_add_node_op,
    build_all_memory_link_ops, build_write_memory_op, diff_graph_data, extract_result_id,
    next_byte_bounded_batch_end, prepare_graph_data, types_missing_in,
};

pub const MAX_GRAPHS_PER_USER: usize = 10;
pub const MAX_MEMORIES_PER_USER: usize = 50_000;
pub const DEFAULT_BATCH_SIZE: usize = 100;

#[derive(Clone, Debug)]
pub struct MigrateOptions {
    pub source: EndpointConfig,
    pub target: EndpointConfig,
    pub graphs: Vec<String>,
    pub include_candidates: bool,
    pub include_history: bool,
    pub scrub_pii: bool,
    pub checkpoint_dir: Option<PathBuf>,
    pub run_id: Option<String>,
    pub batch_size: usize,
    pub max_graphs: Option<usize>,
    pub max_memories: Option<usize>,
    pub retry_policy: RetryPolicy,
}

impl MigrateOptions {
    #[must_use]
    pub fn new(source: EndpointConfig, target: EndpointConfig) -> Self {
        Self {
            source,
            target,
            graphs: Vec::new(),
            include_candidates: false,
            include_history: false,
            scrub_pii: false,
            checkpoint_dir: None,
            run_id: None,
            batch_size: DEFAULT_BATCH_SIZE,
            max_graphs: None,
            max_memories: None,
            retry_policy: RetryPolicy::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphSnapshot {
    pub summary: GraphPlanSummary,
    pub ontology_doc: Option<Value>,
    pub data: PreparedGraphData,
}

#[derive(Clone, Debug)]
pub struct MigrationPlan {
    pub run_id: String,
    pub source: EndpointConfig,
    pub target: EndpointConfig,
    pub include_candidates: bool,
    pub include_history: bool,
    pub scrub_pii: bool,
    pub batch_size: usize,
    pub checkpoint_dir: Option<PathBuf>,
    pub retry_policy: RetryPolicy,
    pub existing_cloud_graphs: usize,
    pub existing_cloud_memories: usize,
    pub graph_limit: usize,
    pub memory_limit: usize,
    pub graphs: Vec<GraphSnapshot>,
}

impl MigrationPlan {
    #[must_use]
    pub fn summaries(&self) -> Vec<GraphPlanSummary> {
        self.graphs.iter().map(|g| g.summary.clone()).collect()
    }

    #[must_use]
    pub fn total_new_graphs(&self) -> usize {
        self.graphs
            .iter()
            .filter(|g| !g.summary.exists_on_cloud)
            .map(|g| g.summary.cloud_graph.as_str())
            .collect::<HashSet<_>>()
            .len()
    }

    #[must_use]
    pub fn total_new_entities(&self) -> usize {
        self.graphs.iter().map(|g| g.summary.new_entities).sum()
    }

    #[must_use]
    pub fn total_new_memories(&self) -> usize {
        self.graphs.iter().map(|g| g.summary.new_memories).sum()
    }

    #[must_use]
    pub fn total_new_edges(&self) -> usize {
        self.graphs.iter().map(|g| g.summary.new_edges).sum()
    }

    #[must_use]
    pub fn total_already_synced(&self) -> usize {
        self.graphs
            .iter()
            .map(|g| {
                g.summary.already_on_cloud_entities
                    + g.summary.already_on_cloud_memories
                    + g.summary.already_on_cloud_edges
            })
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphMigrationResult {
    pub local_graph: String,
    pub cloud_graph: String,
    pub is_custom_ontology: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology_binding: Option<String>,
    pub ontology_imported: bool,
    pub stats: GraphExecutionStats,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub run_id: String,
    pub dry_run: bool,
    pub source_url: String,
    pub target_url: String,
    pub graphs: Vec<GraphMigrationResult>,
    pub entities_created: usize,
    pub entities_deduplicated: usize,
    pub memories_created: usize,
    pub memories_deduplicated: usize,
    pub edges_created: usize,
    pub edges_deduplicated: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_path: Option<String>,
}

fn new_run_id() -> String {
    let ts = Utc::now().format("%Y%m%dT%H%M%SZ");
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    format!("mig-{ts}-{suffix}")
}

fn graph_name_of(meta: &Value) -> Option<String> {
    meta.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn count_target_memories(raw_nodes: &[Value]) -> usize {
    raw_nodes
        .iter()
        .filter(|n| {
            !crate::ops::is_derived_record(n) && n.get("content").and_then(Value::as_str).is_some()
        })
        .count()
}

fn estimate_memories_from_stats(stats: &Value) -> usize {
    if let Some(statuses) = stats.get("node_statuses").and_then(Value::as_object) {
        let total: usize = statuses
            .values()
            .filter_map(Value::as_u64)
            .filter_map(|v| usize::try_from(v).ok())
            .sum();
        if total > 0 {
            return total;
        }
    }
    stats
        .get("nodes")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0)
}

pub async fn plan<F>(opts: &MigrateOptions, mut on_event: F) -> Result<MigrationPlan, MigrateError>
where
    F: FnMut(MigrateEvent),
{
    opts.source.validate()?;
    opts.target.validate()?;
    let client = MigrateHttpClient::new(opts.retry_policy)?;
    let run_id = opts.run_id.clone().unwrap_or_else(new_run_id);

    on_event(MigrateEvent::Preflight {
        stage: "source".to_owned(),
        message: format!("connecting to local server {}", opts.source.url),
    });
    let (source_graphs_raw, _) = client.list_graphs(&opts.source).await?;

    let mut source_by_name: BTreeMap<String, Value> = BTreeMap::new();
    let mut all_custom_ontologies: HashSet<String> = HashSet::new();
    for g in source_graphs_raw {
        let Some(name) = graph_name_of(&g) else {
            continue;
        };
        if is_system_ontology_graph(&name) {
            continue;
        }
        if is_custom_ontology_graph(&g) {
            all_custom_ontologies.insert(name.clone());
            all_custom_ontologies.insert(cloud_graph_alias(&name));
        }
        source_by_name.insert(name, g);
    }

    let mut selected_names: HashSet<String> = HashSet::new();
    if opts.graphs.is_empty() {
        for name in source_by_name.keys() {
            selected_names.insert(name.clone());
        }
    } else {
        for req_name in &opts.graphs {
            let trimmed = req_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !source_by_name.contains_key(trimmed) {
                return Err(MigrateError::GraphNotFound {
                    graph: trimmed.to_owned(),
                });
            }
            selected_names.insert(trimmed.to_owned());
            if let Some(meta) = source_by_name.get(trimmed)
                && let Some(pinned) = pinned_ontology_graph_name(meta.get("ontology"))
                && source_by_name
                    .get(&pinned)
                    .is_some_and(is_custom_ontology_graph)
            {
                selected_names.insert(pinned);
            }
        }
    }

    let mut selected_custom_ontologies: HashSet<String> = HashSet::new();
    for name in &selected_names {
        if let Some(meta) = source_by_name.get(name)
            && is_custom_ontology_graph(meta)
        {
            selected_custom_ontologies.insert(name.clone());
            selected_custom_ontologies.insert(cloud_graph_alias(name));
        }
    }

    let mut ordered_names: Vec<String> = selected_names.into_iter().collect();
    ordered_names.sort_by(|a, b| {
        let a_ont = source_by_name.get(a).is_some_and(is_custom_ontology_graph);
        let b_ont = source_by_name.get(b).is_some_and(is_custom_ontology_graph);
        let a_rank = if a_ont {
            0u8
        } else if a == "default" {
            1u8
        } else {
            2u8
        };
        let b_rank = if b_ont {
            0u8
        } else if b == "default" {
            1u8
        } else {
            2u8
        };
        (a_rank, a).cmp(&(b_rank, b))
    });

    let mut alias_sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in &ordered_names {
        alias_sources
            .entry(cloud_graph_alias(name))
            .or_default()
            .push(name.clone());
    }
    for (cloud_graph, local_graphs) in alias_sources {
        if local_graphs.len() > 1 && cloud_graph != DEFAULT_GRAPH_NAME {
            return Err(MigrateError::AliasCollision {
                cloud_graph,
                local_graphs,
            });
        }
    }

    on_event(MigrateEvent::Preflight {
        stage: "target".to_owned(),
        message: format!("checking target cloud server {}", opts.target.url),
    });
    let (target_graphs_raw, server_quotas) = client.list_graphs(&opts.target).await?;

    let mut target_graph_names: HashSet<String> = HashSet::new();
    let mut target_custom_ontology_names: HashSet<String> = HashSet::new();
    for g in &target_graphs_raw {
        if let Some(name) = graph_name_of(g)
            && !is_system_ontology_graph(&name)
        {
            if is_custom_ontology_graph(g) {
                target_custom_ontology_names.insert(name.clone());
            }
            target_graph_names.insert(name);
        }
    }

    let graph_limit = opts
        .max_graphs
        .or(server_quotas.max_graphs)
        .unwrap_or(MAX_GRAPHS_PER_USER);
    let memory_limit = opts
        .max_memories
        .or(server_quotas.max_memories)
        .unwrap_or(MAX_MEMORIES_PER_USER);

    let existing_cloud_graphs = target_graph_names.len();
    let new_graphs_needed = ordered_names
        .iter()
        .map(|local| cloud_graph_alias(local))
        .collect::<HashSet<String>>()
        .difference(&target_graph_names)
        .count();

    if existing_cloud_graphs.saturating_add(new_graphs_needed) > graph_limit {
        return Err(MigrateError::GraphLimitExceeded {
            existing: existing_cloud_graphs,
            needed: new_graphs_needed,
            limit: graph_limit,
        });
    }

    let now = Utc::now();
    let filter = SnapshotFilter {
        include_candidates: opts.include_candidates,
        include_history: opts.include_history,
        now,
    };

    let mut snapshots: Vec<GraphSnapshot> = Vec::with_capacity(ordered_names.len());
    let mut visited_target_graphs: HashSet<String> = HashSet::new();
    let mut existing_cloud_memories = 0usize;

    for local_graph in &ordered_names {
        let Some(meta) = source_by_name.get(local_graph) else {
            continue;
        };
        let is_custom_ont = is_custom_ontology_graph(meta);
        let cloud_graph = cloud_graph_alias(local_graph);
        let ontology_binding = if is_custom_ont {
            Some("metamodel".to_owned())
        } else {
            normalize_cloud_ontology_binding(meta.get("ontology"), &selected_custom_ontologies)
        };
        let exists_on_cloud = target_graph_names.contains(&cloud_graph);

        let ontology_doc = if is_custom_ont {
            Some(client.get_ontology(&opts.source, local_graph).await?)
        } else {
            None
        };

        let (data, diff) = if is_custom_ont {
            visited_target_graphs.insert(cloud_graph.clone());
            (
                PreparedGraphData::default(),
                crate::ops::GraphDiff::default(),
            )
        } else {
            let src_nodes = client.list_all_nodes(&opts.source, local_graph).await?;
            let src_edges = client.list_all_edges(&opts.source, local_graph).await?;
            let prepared = prepare_graph_data(&src_nodes, &src_edges, &filter);
            if exists_on_cloud {
                let dst_nodes = client.list_all_nodes(&opts.target, &cloud_graph).await?;
                let dst_edges = client.list_all_edges(&opts.target, &cloud_graph).await?;
                if visited_target_graphs.insert(cloud_graph.clone()) {
                    existing_cloud_memories =
                        existing_cloud_memories.saturating_add(count_target_memories(&dst_nodes));
                }
                let diff = diff_graph_data(&prepared, &dst_nodes, &dst_edges, now);
                (prepared, diff)
            } else {
                let diff = diff_graph_data(&prepared, &[], &[], now);
                (prepared, diff)
            }
        };

        let (unknown_node_types, unknown_edge_types) = if exists_on_cloud && !is_custom_ont {
            client
                .get_ontology(&opts.target, &cloud_graph)
                .await
                .map(|schema| types_missing_in(&schema, &data))
                .unwrap_or_default()
        } else {
            Default::default()
        };

        snapshots.push(GraphSnapshot {
            summary: GraphPlanSummary {
                local_graph: local_graph.clone(),
                cloud_graph,
                is_custom_ontology: is_custom_ont,
                ontology_binding,
                exists_on_cloud,
                local_entities: diff.local_entities,
                already_on_cloud_entities: diff.already_on_cloud_entities,
                new_entities: diff.new_entities,
                local_memories: diff.local_memories,
                already_on_cloud_memories: diff.already_on_cloud_memories,
                new_memories: diff.new_memories,
                local_edges: diff.local_edges,
                already_on_cloud_edges: diff.already_on_cloud_edges,
                new_edges: diff.new_edges,
                unknown_node_types,
                unknown_edge_types,
            },
            ontology_doc,
            data,
        });
    }

    for other_target in &target_graph_names {
        if visited_target_graphs.contains(other_target)
            || target_custom_ontology_names.contains(other_target)
        {
            continue;
        }
        if let Ok(stats) = client.graph_stats(&opts.target, other_target).await {
            existing_cloud_memories =
                existing_cloud_memories.saturating_add(estimate_memories_from_stats(&stats));
        }
    }

    let total_new_memories: usize = snapshots.iter().map(|g| g.summary.new_memories).sum();
    if existing_cloud_memories.saturating_add(total_new_memories) > memory_limit {
        return Err(MigrateError::MemoryQuotaExceeded {
            existing: existing_cloud_memories,
            needed: total_new_memories,
            limit: memory_limit,
        });
    }

    let plan = MigrationPlan {
        run_id: run_id.clone(),
        source: opts.source.clone(),
        target: opts.target.clone(),
        include_candidates: opts.include_candidates,
        include_history: opts.include_history,
        scrub_pii: opts.scrub_pii,
        batch_size: opts.batch_size.clamp(1, 500),
        checkpoint_dir: opts.checkpoint_dir.clone(),
        retry_policy: opts.retry_policy,
        existing_cloud_graphs,
        existing_cloud_memories,
        graph_limit,
        memory_limit,
        graphs: snapshots,
    };

    on_event(MigrateEvent::Plan {
        run_id,
        source_url: plan.source.url.clone(),
        target_url: plan.target.url.clone(),
        graphs: plan.summaries(),
        total_new_graphs: plan.total_new_graphs(),
        total_new_entities: plan.total_new_entities(),
        total_new_memories: plan.total_new_memories(),
        total_new_edges: plan.total_new_edges(),
        total_already_synced: plan.total_already_synced(),
    });

    Ok(plan)
}

fn check_cancelled(
    cancel: Option<&AtomicBool>,
    run_id: &str,
    checkpoint_path: Option<&Path>,
) -> Result<(), MigrateError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(MigrateError::Cancelled {
            run_id: run_id.to_owned(),
            checkpoint_path: checkpoint_path.map(|p| p.display().to_string()),
        });
    }
    Ok(())
}

fn normalize_cancel_err(
    err: MigrateError,
    run_id: &str,
    checkpoint_path: Option<&Path>,
) -> MigrateError {
    match err {
        MigrateError::Cancelled { .. } => MigrateError::Cancelled {
            run_id: run_id.to_owned(),
            checkpoint_path: checkpoint_path.map(|p| p.display().to_string()),
        },
        other => other,
    }
}

fn persist_cp(
    dir: Option<&Path>,
    cp: &mut MigrationCheckpoint,
) -> Result<Option<PathBuf>, MigrateError> {
    cp.updated_at = Utc::now().to_rfc3339();
    match dir {
        Some(d) => Ok(Some(save_checkpoint(d, cp)?)),
        None => Ok(None),
    }
}

#[derive(Clone, Copy)]
struct SendOptions {
    scrub_pii: bool,
    skip_refused: bool,
}

async fn apply_ops_with_bisect(
    client: &MigrateHttpClient,
    target: &EndpointConfig,
    cloud_name: &str,
    idem_prefix: &str,
    ops: &[Value],
    options: SendOptions,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Value>, MigrateError> {
    let idem_prefix = format!("{idem_prefix}:{}", operations_hash(ops));
    let mut stack: Vec<(usize, usize, String)> = vec![(0, ops.len(), idem_prefix.clone())];
    let mut collected: Vec<Value> = Vec::with_capacity(ops.len());

    while let Some((lo, hi, key)) = stack.pop() {
        let slice = &ops[lo..hi];
        let body = json!({
            "idempotency_key": key,
            "operations": slice,
        });
        match client
            .apply_batch_with_cancel(target, cloud_name, &body, options.scrub_pii, cancel)
            .await
        {
            Ok(resp) => {
                if let Some(results) = resp.get("results").and_then(Value::as_array) {
                    collected.extend(results.iter().cloned());
                }
            }
            Err(err)
                if slice.len() > 1
                    && (matches!(err, MigrateError::PayloadTooLarge { .. })
                        || err.is_too_slow()
                        || options.skip_refused && err.is_refusal()) =>
            {
                let mid = lo + slice.len() / 2;
                stack.push((mid, hi, format!("{idem_prefix}:r{mid}_{hi}")));
                stack.push((lo, mid, format!("{idem_prefix}:l{lo}_{mid}")));
            }
            Err(err) if options.skip_refused && err.is_refusal() => collected.push(Value::Null),
            Err(err) => return Err(err),
        }
    }

    Ok(collected)
}

fn new_graph_checkpoint(g: &GraphSnapshot) -> GraphCheckpoint {
    GraphCheckpoint {
        local_graph: g.summary.local_graph.clone(),
        cloud_graph: g.summary.cloud_graph.clone(),
        is_custom_ontology: g.summary.is_custom_ontology,
        ontology_binding: g.summary.ontology_binding.clone(),
        graph_created: g.summary.exists_on_cloud,
        ontology_synced: !g.summary.is_custom_ontology,
        nodes_cursor: 0,
        nodes_done: g.summary.is_custom_ontology,
        memories_cursor: 0,
        memories_done: g.summary.is_custom_ontology,
        links_cursor: 0,
        links_done: g.summary.is_custom_ontology,
        edges_cursor: 0,
        edges_done: g.summary.is_custom_ontology,
        verified: false,
        id_map: BTreeMap::new(),
        stats: GraphExecutionStats::default(),
    }
}

pub async fn execute<F>(
    plan: &MigrationPlan,
    cancel: Option<&AtomicBool>,
    on_event: F,
) -> Result<MigrationReport, MigrateError>
where
    F: FnMut(MigrateEvent),
{
    plan.source.validate()?;
    plan.target.validate()?;
    let now_str = Utc::now().to_rfc3339();
    let checkpoint = MigrationCheckpoint {
        version: CHECKPOINT_VERSION,
        run_id: plan.run_id.clone(),
        created_at: now_str.clone(),
        updated_at: now_str,
        source_url: plan.source.url.clone(),
        target_url: plan.target.url.clone(),
        include_candidates: plan.include_candidates,
        include_history: plan.include_history,
        scrub_pii: plan.scrub_pii,
        batch_size: plan.batch_size,
        completed: false,
        graphs: plan.graphs.iter().map(new_graph_checkpoint).collect(),
    };
    execute_with_checkpoint(plan, checkpoint, cancel, on_event).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "resumes a checkpoint with explicit credentials, scrub_pii upgrade, retry, cancel, and event callback"
)]
pub async fn resume<F>(
    checkpoint_dir: &Path,
    run_id: Option<&str>,
    source_token: Option<String>,
    target_token: Option<String>,
    scrub_pii: bool,
    retry_policy: RetryPolicy,
    cancel: Option<&AtomicBool>,
    mut on_event: F,
) -> Result<MigrationReport, MigrateError>
where
    F: FnMut(MigrateEvent),
{
    let mut checkpoint = match run_id {
        Some(id) => load_checkpoint(checkpoint_dir, id)?,
        None => match find_latest_incomplete_checkpoint(checkpoint_dir)? {
            Some((_, cp)) => cp,
            None => {
                return Err(MigrateError::CheckpointNotFound {
                    message: format!(
                        "no incomplete migration checkpoints found in {}",
                        checkpoint_dir.display()
                    ),
                });
            }
        },
    };

    validate_endpoint_url(&checkpoint.source_url)?;
    validate_endpoint_url(&checkpoint.target_url)?;

    if checkpoint.completed {
        let report = report_from_checkpoint(
            &checkpoint,
            Some(crate::checkpoint::checkpoint_path(
                checkpoint_dir,
                &checkpoint.run_id,
            )),
        );
        return Ok(report);
    }

    if scrub_pii && !checkpoint.scrub_pii {
        checkpoint.scrub_pii = true;
        let _ = persist_cp(Some(checkpoint_dir), &mut checkpoint)?;
    }

    let mut opts = MigrateOptions::new(
        EndpointConfig::new(&checkpoint.source_url, source_token),
        EndpointConfig::new(&checkpoint.target_url, target_token),
    );
    opts.graphs = checkpoint
        .graphs
        .iter()
        .map(|g| g.local_graph.clone())
        .collect();
    opts.include_candidates = checkpoint.include_candidates;
    opts.include_history = checkpoint.include_history;
    opts.scrub_pii = checkpoint.scrub_pii;
    if checkpoint.batch_size > 0 {
        opts.batch_size = checkpoint.batch_size;
    }
    opts.checkpoint_dir = Some(checkpoint_dir.to_path_buf());
    opts.run_id = Some(checkpoint.run_id.clone());
    opts.retry_policy = retry_policy;

    let mut rebuilt = plan(&opts, &mut on_event).await?;
    for g in &mut checkpoint.graphs {
        if let Some(snap) = rebuilt
            .graphs
            .iter_mut()
            .find(|s| s.summary.local_graph == g.local_graph)
        {
            if g.cloud_graph != snap.summary.cloud_graph {
                *g = new_graph_checkpoint(snap);
            }
            skip_sent_rows(g, &mut snap.data);
        }
    }
    execute_with_checkpoint(&rebuilt, checkpoint, cancel, on_event).await
}

fn skip_sent_rows(cp: &mut GraphCheckpoint, data: &mut PreparedGraphData) {
    let is_left = |id: &str| !cp.id_map.contains_key(id);
    data.entities.sort_by_key(|n| is_left(&n.local_id));
    data.memories.sort_by_key(|m| is_left(&m.local_id));
    cp.nodes_cursor = data.entities.partition_point(|n| !is_left(&n.local_id));
    cp.memories_cursor = data.memories.partition_point(|m| !is_left(&m.local_id));
    if !cp.links_done {
        cp.links_cursor = 0;
        cp.stats.links_added = 0;
    }
    if !cp.edges_done {
        cp.edges_cursor = 0;
        cp.stats.edges_created = 0;
        cp.stats.edges_deduplicated = 0;
    }
}

async fn execute_with_checkpoint<F>(
    plan: &MigrationPlan,
    mut checkpoint: MigrationCheckpoint,
    cancel: Option<&AtomicBool>,
    mut on_event: F,
) -> Result<MigrationReport, MigrateError>
where
    F: FnMut(MigrateEvent),
{
    let client = MigrateHttpClient::new(plan.retry_policy)?;
    let cp_dir = plan.checkpoint_dir.as_deref();
    let mut cp_path = persist_cp(cp_dir, &mut checkpoint)?;
    let scrub_pii = plan.scrub_pii || checkpoint.scrub_pii;

    let graph_by_local: HashMap<&str, &GraphSnapshot> = plan
        .graphs
        .iter()
        .map(|g| (g.summary.local_graph.as_str(), g))
        .collect();
    let graph_total = checkpoint.graphs.len();

    for idx in 0..graph_total {
        check_cancelled(cancel, &checkpoint.run_id, cp_path.as_deref())?;
        let local_name = checkpoint.graphs[idx].local_graph.clone();
        let cloud_name = checkpoint.graphs[idx].cloud_graph.clone();
        let is_custom_ont = checkpoint.graphs[idx].is_custom_ontology;
        let ont_binding = checkpoint.graphs[idx].ontology_binding.clone();

        let Some(snap) = graph_by_local.get(local_name.as_str()).copied() else {
            continue;
        };

        on_event(MigrateEvent::GraphStart {
            local_graph: local_name.clone(),
            cloud_graph: cloud_name.clone(),
            is_custom_ontology: is_custom_ont,
            ontology_binding: ont_binding.clone(),
            graph_index: idx + 1,
            graph_total,
        });

        if !checkpoint.graphs[idx].graph_created {
            let create_res = client
                .create_graph_with_cancel(&plan.target, &cloud_name, ont_binding.as_deref(), cancel)
                .await;
            if let Err(raw_err) = create_res {
                let err = normalize_cancel_err(raw_err, &checkpoint.run_id, cp_path.as_deref());
                let _ = persist_cp(cp_dir, &mut checkpoint);
                emit_error(&mut on_event, &err, &checkpoint.run_id);
                return Err(err);
            }
            checkpoint.graphs[idx].graph_created = true;
            cp_path = persist_cp(cp_dir, &mut checkpoint)?;
        }

        if is_custom_ont && !checkpoint.graphs[idx].ontology_synced {
            if let Some(ref doc) = snap.ontology_doc {
                if let Err(raw_err) = client
                    .import_ontology_with_cancel(&plan.target, &cloud_name, doc, cancel)
                    .await
                {
                    let err = normalize_cancel_err(raw_err, &checkpoint.run_id, cp_path.as_deref());
                    let _ = persist_cp(cp_dir, &mut checkpoint);
                    emit_error(&mut on_event, &err, &checkpoint.run_id);
                    return Err(err);
                }
                checkpoint.graphs[idx].ontology_synced = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
                on_event(MigrateEvent::OntologySynced {
                    local_graph: local_name.clone(),
                    cloud_graph: cloud_name.clone(),
                    imported: true,
                });
            } else {
                checkpoint.graphs[idx].ontology_synced = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
            }
        }

        if !is_custom_ont {
            let total_entities = snap.data.entities.len();
            if !checkpoint.graphs[idx].nodes_done {
                let entity_ops: Vec<Value> =
                    snap.data.entities.iter().map(build_add_node_op).collect();
                let mut cursor = checkpoint.graphs[idx].nodes_cursor;
                while cursor < total_entities {
                    check_cancelled(cancel, &checkpoint.run_id, cp_path.as_deref())?;
                    let end = next_byte_bounded_batch_end(
                        &entity_ops,
                        cursor,
                        plan.batch_size,
                        MAX_BATCH_BYTES,
                    );
                    let chunk = &snap.data.entities[cursor..end];
                    let idem_key = format!(
                        "migrate:{}:{}:entities:{cursor}_{end}",
                        checkpoint.run_id, cloud_name
                    );
                    let results = match apply_ops_with_bisect(
                        &client,
                        &plan.target,
                        &cloud_name,
                        &idem_key,
                        &entity_ops[cursor..end],
                        SendOptions {
                            scrub_pii,
                            skip_refused: false,
                        },
                        cancel,
                    )
                    .await
                    {
                        Ok(v) => v,
                        Err(raw_err) => {
                            let err = normalize_cancel_err(
                                raw_err,
                                &checkpoint.run_id,
                                cp_path.as_deref(),
                            );
                            let _ = persist_cp(cp_dir, &mut checkpoint);
                            emit_error(&mut on_event, &err, &checkpoint.run_id);
                            return Err(err);
                        }
                    };
                    for (node, res) in chunk.iter().zip(results.iter()) {
                        if let Some((cloud_id, dedup)) = extract_result_id(res) {
                            checkpoint.graphs[idx]
                                .id_map
                                .insert(node.local_id.clone(), cloud_id);
                            if dedup {
                                checkpoint.graphs[idx].stats.entities_deduplicated += 1;
                            } else {
                                checkpoint.graphs[idx].stats.entities_created += 1;
                            }
                        }
                    }
                    cursor = end;
                    checkpoint.graphs[idx].nodes_cursor = cursor;
                    cp_path = persist_cp(cp_dir, &mut checkpoint)?;
                    on_event(MigrateEvent::BatchProgress {
                        local_graph: local_name.clone(),
                        cloud_graph: cloud_name.clone(),
                        phase: MigratePhase::Entities,
                        processed: cursor,
                        total: total_entities,
                        created: checkpoint.graphs[idx].stats.entities_created,
                        deduplicated: checkpoint.graphs[idx].stats.entities_deduplicated,
                    });
                }
                checkpoint.graphs[idx].nodes_done = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
            }

            let total_memories = snap.data.memories.len();
            if !checkpoint.graphs[idx].memories_done {
                let mut cursor = checkpoint.graphs[idx].memories_cursor;
                while cursor < total_memories {
                    check_cancelled(cancel, &checkpoint.run_id, cp_path.as_deref())?;
                    let remaining_end = (cursor + plan.batch_size).min(total_memories);
                    let candidate_ops: Vec<Value> = snap.data.memories[cursor..remaining_end]
                        .iter()
                        .map(|mem| build_write_memory_op(mem, &checkpoint.graphs[idx].id_map, None))
                        .collect();
                    let rel_end = next_byte_bounded_batch_end(
                        &candidate_ops,
                        0,
                        plan.batch_size,
                        MAX_BATCH_BYTES,
                    );
                    let end = cursor + rel_end;
                    let chunk = &snap.data.memories[cursor..end];
                    let idem_key = format!(
                        "migrate:{}:{}:memories:{cursor}_{end}",
                        checkpoint.run_id, cloud_name
                    );
                    let results = match apply_ops_with_bisect(
                        &client,
                        &plan.target,
                        &cloud_name,
                        &idem_key,
                        &candidate_ops[..rel_end],
                        SendOptions {
                            scrub_pii,
                            skip_refused: false,
                        },
                        cancel,
                    )
                    .await
                    {
                        Ok(v) => v,
                        Err(raw_err) => {
                            let err = normalize_cancel_err(
                                raw_err,
                                &checkpoint.run_id,
                                cp_path.as_deref(),
                            );
                            let _ = persist_cp(cp_dir, &mut checkpoint);
                            emit_error(&mut on_event, &err, &checkpoint.run_id);
                            return Err(err);
                        }
                    };
                    for (mem, res) in chunk.iter().zip(results.iter()) {
                        if let Some((cloud_id, dedup)) = extract_result_id(res) {
                            checkpoint.graphs[idx]
                                .id_map
                                .insert(mem.local_id.clone(), cloud_id);
                            if dedup {
                                checkpoint.graphs[idx].stats.memories_deduplicated += 1;
                            } else {
                                checkpoint.graphs[idx].stats.memories_created += 1;
                            }
                        }
                    }
                    cursor = end;
                    checkpoint.graphs[idx].memories_cursor = cursor;
                    cp_path = persist_cp(cp_dir, &mut checkpoint)?;
                    on_event(MigrateEvent::BatchProgress {
                        local_graph: local_name.clone(),
                        cloud_graph: cloud_name.clone(),
                        phase: MigratePhase::Memories,
                        processed: cursor,
                        total: total_memories,
                        created: checkpoint.graphs[idx].stats.memories_created,
                        deduplicated: checkpoint.graphs[idx].stats.memories_deduplicated,
                    });
                }
                checkpoint.graphs[idx].memories_done = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
            }

            if !checkpoint.graphs[idx].links_done {
                let link_ops =
                    build_all_memory_link_ops(&snap.data.memories, &checkpoint.graphs[idx].id_map);
                let total_links = link_ops.len();
                let mut cursor = checkpoint.graphs[idx].links_cursor;
                while cursor < total_links {
                    check_cancelled(cancel, &checkpoint.run_id, cp_path.as_deref())?;
                    let end = next_byte_bounded_batch_end(
                        &link_ops,
                        cursor,
                        plan.batch_size,
                        MAX_BATCH_BYTES,
                    );
                    let idem_key = format!(
                        "migrate:{}:{}:links:{cursor}_{end}",
                        checkpoint.run_id, cloud_name
                    );
                    if let Err(raw_err) = apply_ops_with_bisect(
                        &client,
                        &plan.target,
                        &cloud_name,
                        &idem_key,
                        &link_ops[cursor..end],
                        SendOptions {
                            scrub_pii,
                            skip_refused: false,
                        },
                        cancel,
                    )
                    .await
                    {
                        let err =
                            normalize_cancel_err(raw_err, &checkpoint.run_id, cp_path.as_deref());
                        let _ = persist_cp(cp_dir, &mut checkpoint);
                        emit_error(&mut on_event, &err, &checkpoint.run_id);
                        return Err(err);
                    }
                    checkpoint.graphs[idx].stats.links_added += end - cursor;
                    cursor = end;
                    checkpoint.graphs[idx].links_cursor = cursor;
                    cp_path = persist_cp(cp_dir, &mut checkpoint)?;
                    on_event(MigrateEvent::BatchProgress {
                        local_graph: local_name.clone(),
                        cloud_graph: cloud_name.clone(),
                        phase: MigratePhase::Links,
                        processed: cursor,
                        total: total_links,
                        created: checkpoint.graphs[idx].stats.links_added,
                        deduplicated: 0,
                    });
                }
                checkpoint.graphs[idx].links_done = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
            }

            if !checkpoint.graphs[idx].edges_done {
                let mut edge_ops: Vec<Value> = Vec::new();
                let mut skipped_edges = 0usize;
                for edge in &snap.data.edges {
                    match build_add_edge_op(edge, &checkpoint.graphs[idx].id_map) {
                        Some(op) => edge_ops.push(op),
                        None => skipped_edges += 1,
                    }
                }
                let total_edges = edge_ops.len();
                let mut cursor = checkpoint.graphs[idx].edges_cursor;
                if cursor == 0 {
                    checkpoint.graphs[idx].stats.edges_skipped = skipped_edges;
                }
                while cursor < total_edges {
                    check_cancelled(cancel, &checkpoint.run_id, cp_path.as_deref())?;
                    let end = next_byte_bounded_batch_end(
                        &edge_ops,
                        cursor,
                        plan.batch_size,
                        MAX_BATCH_BYTES,
                    );
                    let idem_key = format!(
                        "migrate:{}:{}:edges:{cursor}_{end}",
                        checkpoint.run_id, cloud_name
                    );
                    let results = match apply_ops_with_bisect(
                        &client,
                        &plan.target,
                        &cloud_name,
                        &idem_key,
                        &edge_ops[cursor..end],
                        SendOptions {
                            scrub_pii,
                            skip_refused: true,
                        },
                        cancel,
                    )
                    .await
                    {
                        Ok(v) => v,
                        Err(raw_err) => {
                            let err = normalize_cancel_err(
                                raw_err,
                                &checkpoint.run_id,
                                cp_path.as_deref(),
                            );
                            let _ = persist_cp(cp_dir, &mut checkpoint);
                            emit_error(&mut on_event, &err, &checkpoint.run_id);
                            return Err(err);
                        }
                    };
                    checkpoint.graphs[idx].stats.edges_skipped +=
                        results.iter().filter(|r| r.is_null()).count();
                    for res in &results {
                        if let Some((_, dedup)) = extract_result_id(res) {
                            if dedup {
                                checkpoint.graphs[idx].stats.edges_deduplicated += 1;
                            } else {
                                checkpoint.graphs[idx].stats.edges_created += 1;
                            }
                        }
                    }
                    cursor = end;
                    checkpoint.graphs[idx].edges_cursor = cursor;
                    cp_path = persist_cp(cp_dir, &mut checkpoint)?;
                    on_event(MigrateEvent::BatchProgress {
                        local_graph: local_name.clone(),
                        cloud_graph: cloud_name.clone(),
                        phase: MigratePhase::Edges,
                        processed: cursor,
                        total: total_edges,
                        created: checkpoint.graphs[idx].stats.edges_created,
                        deduplicated: checkpoint.graphs[idx].stats.edges_deduplicated,
                    });
                }
                checkpoint.graphs[idx].edges_done = true;
                cp_path = persist_cp(cp_dir, &mut checkpoint)?;
            }
        }

        if !checkpoint.graphs[idx].verified {
            let stats_val = match client
                .graph_stats_with_cancel(&plan.target, &cloud_name, cancel)
                .await
            {
                Ok(v) => v,
                Err(raw_err) => {
                    let err = normalize_cancel_err(raw_err, &checkpoint.run_id, cp_path.as_deref());
                    let _ = persist_cp(cp_dir, &mut checkpoint);
                    emit_error(&mut on_event, &err, &checkpoint.run_id);
                    return Err(err);
                }
            };
            let target_nodes = stats_val
                .get("nodes")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            let target_edges = stats_val
                .get("edges")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            checkpoint.graphs[idx].stats.target_nodes_verified = target_nodes;
            checkpoint.graphs[idx].stats.target_edges_verified = target_edges;
            checkpoint.graphs[idx].verified = true;
            cp_path = persist_cp(cp_dir, &mut checkpoint)?;

            let gstats = &checkpoint.graphs[idx].stats;
            on_event(MigrateEvent::GraphVerified {
                local_graph: local_name,
                cloud_graph: cloud_name,
                entities_synced: gstats.entities_created + gstats.entities_deduplicated,
                memories_synced: gstats.memories_created + gstats.memories_deduplicated,
                edges_synced: gstats.edges_created + gstats.edges_deduplicated,
                target_nodes,
                target_edges,
            });
        }
    }

    checkpoint.completed = true;
    cp_path = persist_cp(cp_dir, &mut checkpoint)?;

    let report = report_from_checkpoint(&checkpoint, cp_path);
    on_event(MigrateEvent::Done {
        run_id: report.run_id.clone(),
        dry_run: false,
        graphs_migrated: report.graphs.len(),
        entities_created: report.entities_created,
        entities_deduplicated: report.entities_deduplicated,
        memories_created: report.memories_created,
        memories_deduplicated: report.memories_deduplicated,
        edges_created: report.edges_created,
        edges_deduplicated: report.edges_deduplicated,
        checkpoint_path: report.checkpoint_path.clone(),
    });
    Ok(report)
}

fn emit_error<F: FnMut(MigrateEvent)>(on_event: &mut F, err: &MigrateError, run_id: &str) {
    on_event(MigrateEvent::Error {
        code: err.code().to_owned(),
        message: err.to_string(),
        run_id: Some(run_id.to_owned()),
        resumable: err.is_resumable(),
    });
}

fn report_from_checkpoint(cp: &MigrationCheckpoint, cp_path: Option<PathBuf>) -> MigrationReport {
    let mut entities_created = 0usize;
    let mut entities_deduplicated = 0usize;
    let mut memories_created = 0usize;
    let mut memories_deduplicated = 0usize;
    let mut edges_created = 0usize;
    let mut edges_deduplicated = 0usize;
    let mut graphs = Vec::with_capacity(cp.graphs.len());

    for g in &cp.graphs {
        entities_created += g.stats.entities_created;
        entities_deduplicated += g.stats.entities_deduplicated;
        memories_created += g.stats.memories_created;
        memories_deduplicated += g.stats.memories_deduplicated;
        edges_created += g.stats.edges_created;
        edges_deduplicated += g.stats.edges_deduplicated;
        graphs.push(GraphMigrationResult {
            local_graph: g.local_graph.clone(),
            cloud_graph: g.cloud_graph.clone(),
            is_custom_ontology: g.is_custom_ontology,
            ontology_binding: g.ontology_binding.clone(),
            ontology_imported: g.is_custom_ontology && g.ontology_synced,
            stats: g.stats.clone(),
        });
    }

    MigrationReport {
        run_id: cp.run_id.clone(),
        dry_run: false,
        source_url: cp.source_url.clone(),
        target_url: cp.target_url.clone(),
        graphs,
        entities_created,
        entities_deduplicated,
        memories_created,
        memories_deduplicated,
        edges_created,
        edges_deduplicated,
        checkpoint_path: cp_path.map(|p| p.display().to_string()),
    }
}
