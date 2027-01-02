use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;

use crate::core::entity_alias::AliasEntry;
use crate::core::graph::build::GraphFacts;
use crate::core::graph::types::{Edge, GraphGcReport, GraphStats, Node};
use crate::core::search::nodes::Condition;
use crate::core::search::vector::VectorHit;
use crate::core::types::{MemoryFile, MemoryWrite, SourceNode};
use crate::core::vocab::Vocabulary;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default)]
pub struct Candidates<'a> {
    pub revision: Option<i64>,
    pub kind: Option<&'a str>,
    pub conditions: &'a [Condition],
    pub order_by: Option<(&'a str, bool)>,
}

#[derive(Debug)]
pub enum StoreError {
    Message(String),
    Io(std::io::Error),
    Persistence(Box<StoreError>),
    Busy(String),
}

impl StoreError {
    #[must_use]
    pub fn message(text: impl Into<String>) -> Self {
        StoreError::Message(text.into())
    }

    #[must_use]
    pub fn is_persistence(&self) -> bool {
        matches!(self, StoreError::Persistence(_))
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        match self {
            StoreError::Busy(_) => true,
            StoreError::Persistence(cause) => cause.is_busy(),
            StoreError::Message(_) | StoreError::Io(_) => false,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Message(text) | StoreError::Busy(text) => formatter.write_str(text),
            StoreError::Io(error) => write!(formatter, "{error}"),
            StoreError::Persistence(_) => formatter.write_str("Database storage operation failed"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Message(_) | StoreError::Busy(_) => None,
            StoreError::Io(error) => Some(error),
            StoreError::Persistence(cause) => Some(cause.as_ref()),
        }
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        StoreError::Io(error)
    }
}

pub type LockedWork<'a, T> =
    std::pin::Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryEmbeddingRow {
    pub node_id: String,
    pub content_hash: String,
    pub model_id: String,
    pub dims: usize,
    pub vec: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEmbeddingRow {
    pub node_id: String,
    pub content_hash: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingStamp {
    pub identity: String,
    pub revision: i64,
    pub vectors: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingStoreStats {
    pub total_live: u64,
    pub embedded_for_model: u64,
    pub pending_for_model: u64,
    pub stale_models: u64,
    pub dims: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntityVectorHit {
    pub node_id: String,
    pub kind: String,
    pub label: String,
    pub cosine: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallEventRecord {
    pub at_iso: String,
    pub actor: String,
    pub agent: Option<String>,
    pub session_key: Option<String>,
    pub workspace: Option<String>,
    pub memory_ids: Vec<String>,
    pub playbook_ids: Vec<String>,
    pub telemetry: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRecallEvent {
    pub id: i64,
    pub at: String,
    pub actor: String,
    pub agent: Option<String>,
    pub session_key: Option<String>,
    pub workspace: Option<String>,
    pub memory_ids: Vec<String>,
    pub playbook_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphEventWrite {
    pub at_iso: String,
    pub kind: String,
    pub actor: String,
    pub agent: Option<String>,
    pub session_key: Option<String>,
    pub workspace: Option<String>,
    pub targets: Vec<String>,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEventRecord {
    pub id: i64,
    pub at: String,
    pub kind: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub targets: Vec<String>,
    pub payload: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEventQuery {
    pub reader: String,
    pub after_id: i64,
    pub since: Option<f64>,
    pub kinds: Vec<String>,
    pub workspace: Option<String>,
    pub target_id: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentReuseRow {
    pub agent: String,
    pub recalls: usize,
    pub memories_delivered: usize,
    pub playbook_recalls: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrossHarnessFlowRow {
    pub from_agent: String,
    pub to_agent: String,
    pub count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DailyReuseRow {
    pub date: String,
    pub recalls: usize,
    pub cross_harness_reuses: usize,
    pub playbook_recalls: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentTransferRow {
    pub at: String,
    pub memory_id: String,
    pub content_snippet: Option<String>,
    pub fallback_label: String,
    pub node_type: String,
    pub workspace: Option<String>,
    pub from_agent: String,
    pub to_agent: String,
    pub actor: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReuseMetricsAggregate {
    pub recalls: usize,
    pub memories_delivered: usize,
    pub unique_memories_recalled: usize,
    pub cross_harness_reuses: usize,
    pub playbook_recalls: usize,
    pub by_agent: Vec<AgentReuseRow>,
    pub cross_harness_flows: Vec<CrossHarnessFlowRow>,
    pub daily: Vec<DailyReuseRow>,
    pub recent_transfers: Vec<RecentTransferRow>,
}

pub const INJECTION_EVENT_KIND: &str = "memory.injected";
pub const USEFULNESS_EVENT_KIND: &str = "memory.usefulness";
pub const USED_EVENT_KIND: &str = "memory.used";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageField {
    Delivered,
    Judged,
    Used,
    Misleading,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetractionCandidateRow {
    pub id: String,
    pub content_preview: String,
    pub delivered: i64,
    pub judged: i64,
    pub used: i64,
    pub misleading: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[must_use]
pub fn utilization_rate(used: usize, judged: usize) -> f64 {
    if judged == 0 {
        0.0
    } else {
        used as f64 / judged as f64
    }
}

#[must_use]
pub fn percentile_disc(samples: &[f64], p: f64) -> Option<f64> {
    let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((p * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted.get(idx).copied()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InjectionMetrics {
    pub injections: usize,
    pub memories_injected: usize,
    pub playbooks_injected: usize,
    pub curated_injected: usize,
    pub items_injected: usize,
    pub in_session_repeats: usize,
    pub tokens_p50: usize,
    pub tokens_p95: usize,
    pub recall_ms_p50: Option<f64>,
    pub recall_ms_p95: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionAgeBuckets {
    pub under_1h: usize,
    pub under_1d: usize,
    pub under_7d: usize,
    pub under_30d: usize,
    pub older: usize,
    pub unknown: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionQuality {
    pub sessions: usize,
    pub items: usize,
    pub echo: usize,
    pub late: usize,
    #[serde(default)]
    pub used: usize,
    #[serde(default)]
    pub judged: usize,
    #[serde(default)]
    pub misleading: usize,
    #[serde(default)]
    pub utilization: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_ms_p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_ms_p95: Option<f64>,
    pub age: InjectionAgeBuckets,
    pub kinds: BTreeMap<String, usize>,
}

impl InjectionQuality {
    pub fn add(&mut self, other: &Self) {
        self.sessions += other.sessions;
        self.items += other.items;
        self.echo += other.echo;
        self.late += other.late;
        self.used += other.used;
        self.judged += other.judged;
        self.misleading += other.misleading;
        self.utilization = utilization_rate(self.used, self.judged);
        self.age.under_1h += other.age.under_1h;
        self.age.under_1d += other.age.under_1d;
        self.age.under_7d += other.age.under_7d;
        self.age.under_30d += other.age.under_30d;
        self.age.older += other.age.older;
        self.age.unknown += other.age.unknown;
        for (kind, n) in &other.kinds {
            *self.kinds.entry(kind.clone()).or_default() += n;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInjectionQuality {
    pub session_key: String,
    pub agent: String,
    pub quality: InjectionQuality,
    pub recall_ms_samples: Vec<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct BatchReads {
    pub namespace: String,
    pub hashes: Vec<String>,
    pub entities: Vec<String>,
    pub read: Vec<String>,
    pub updated: Vec<String>,
}

pub trait StorageLike: Send + Sync {
    fn aliases(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Vec<AliasEntry>, StoreError>> + Send;

    fn principal_entity(&self) -> impl Future<Output = Result<Option<String>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    fn idem_get(&self, fp: &str)
    -> impl Future<Output = Result<Option<String>, StoreError>> + Send;

    fn idem_put(&self, fp: &str, body: &str)
    -> impl Future<Output = Result<(), StoreError>> + Send;

    fn with_lock<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: LockedWork<'a, T>,
    ) -> LockedWork<'a, T>;

    fn with_batch<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: LockedWork<'a, T>,
    ) -> LockedWork<'a, Option<T>> {
        Box::pin(async move { self.with_lock(key, work).await.map(Some) })
    }

    fn prefetch(&self, _reads: &BatchReads) -> impl Future<Output = Result<(), StoreError>> + Send {
        std::future::ready(Ok(()))
    }

    fn flush_batch(&self) -> impl Future<Output = Result<(), StoreError>> + Send {
        std::future::ready(Ok(()))
    }

    fn id_is_free(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        async move { Ok(self.latest_nodes_by_ids(&[id.to_owned()]).await?.is_empty()) }
    }

    fn write_memory(
        &self,
        write: MemoryWrite,
    ) -> impl Future<Output = Result<PathBuf, StoreError>> + Send;
    fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send;
    fn get_memory_for_update(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send {
        self.get_memory_by_id(id, namespace)
    }

    fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send;

    fn read_memories_where(
        &self,
        namespace: &str,
        field: &'static str,
        val: &str,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move {
            let needle = if field == "entityRef" {
                Some(crate::core::entity_alias::normalize_entity(val))
            } else {
                None
            };
            Ok(self
                .read_all_memories(Some(namespace))
                .await?
                .into_iter()
                .filter(|m| {
                    let Some(raw) = m.frontmatter.get(field).and_then(Value::as_str) else {
                        return false;
                    };
                    match &needle {
                        Some(norm) => crate::core::entity_alias::normalize_entity(raw) == *norm,
                        None => raw == val,
                    }
                })
                .collect())
        }
    }

    fn memory_versions(
        &self,
        ns: &str,
    ) -> impl Future<Output = Result<Option<Vec<(String, String)>>, StoreError>> + Send {
        let _ = ns;
        async { Ok(None) }
    }

    fn memory_changes(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let _ = (from, to);
        None
    }

    fn memories_by_ids(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move {
            let mut out = Vec::new();
            for id in ids {
                if let Some(file) = self.get_memory_by_id(id, None).await? {
                    out.push(file);
                }
            }
            Ok(out)
        }
    }

    fn graph_facts(
        &self,
        ns: &str,
    ) -> impl Future<Output = Result<Option<Vec<GraphFacts>>, StoreError>> + Send {
        let _ = ns;
        std::future::ready(Ok(None))
    }

    fn graph_facts_by_ids(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Option<Vec<GraphFacts>>, StoreError>> + Send {
        let _ = ids;
        std::future::ready(Ok(None))
    }

    fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send;
    fn record_access(
        &self,
        id: &str,
        at_iso: &str,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
    fn record_access_many(
        &self,
        ids: &[String],
        at_iso: &str,
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        async move {
            let mut first = None;
            for id in ids {
                if let Err(err) = self.record_access(id, at_iso).await
                    && first.is_none()
                {
                    first = Some(err);
                }
            }
            first.map_or(Ok(()), Err)
        }
    }

    fn record_recurrence(
        &self,
        id: &str,
        at_iso: &str,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    fn bump_usage(
        &self,
        ids: &[String],
        field: UsageField,
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = (ids, field);
        std::future::ready(Ok(()))
    }

    fn retraction_candidates(
        &self,
        min_misleading: i64,
        workspace: Option<&str>,
    ) -> impl Future<Output = Result<Vec<RetractionCandidateRow>, StoreError>> + Send {
        let _ = (min_misleading, workspace);
        std::future::ready(Ok(Vec::new()))
    }
    fn erase_node(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Ok(false))
    }

    fn node_versions(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move { Ok(self.get_memory_by_id(id, None).await?.into_iter().collect()) }
    }

    fn memory_revision(&self) -> impl Future<Output = Result<Option<String>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    fn schema_version(
        &self,
    ) -> impl Future<Output = Result<Option<(i64, i64)>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    fn graph_revision(&self) -> impl Future<Output = Result<Option<i64>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    fn revisions(
        &self,
    ) -> impl Future<Output = Result<(Option<String>, Option<i64>), StoreError>> + Send {
        async move {
            let mem = self.memory_revision().await?;
            let graph = self.graph_revision().await?;
            Ok((mem, graph))
        }
    }

    fn nodes_at(
        &self,
        rev: Option<i64>,
    ) -> impl Future<Output = Result<Vec<Node>, StoreError>> + Send {
        let _ = rev;
        std::future::ready(Ok(Vec::new()))
    }

    fn candidate_nodes(
        &self,
        ask: Candidates<'_>,
        cap: usize,
    ) -> impl Future<Output = Result<(Vec<Node>, bool), StoreError>> + Send {
        let _ = cap;
        async move { Ok((self.nodes_at(ask.revision).await?, true)) }
    }

    fn node_changes(
        &self,
        from_rev: i64,
        to_rev: i64,
    ) -> impl Future<Output = Result<Option<Vec<String>>, StoreError>> + Send {
        let _ = (from_rev, to_rev);
        std::future::ready(Ok(None))
    }

    fn edges_at(
        &self,
        rev: Option<i64>,
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        let _ = rev;
        std::future::ready(Ok(Vec::new()))
    }

    fn node_by_id(
        &self,
        id: &str,
        revision: Option<i64>,
    ) -> impl Future<Output = Result<Option<Node>, StoreError>> + Send {
        async move {
            Ok(self
                .nodes_at(revision)
                .await?
                .into_iter()
                .find(|n| n.id == id))
        }
    }

    fn edge_by_id(
        &self,
        id: &str,
        revision: Option<i64>,
    ) -> impl Future<Output = Result<Option<Edge>, StoreError>> + Send {
        async move {
            Ok(self
                .edges_at(revision)
                .await?
                .into_iter()
                .find(|e| e.id == id))
        }
    }

    fn list_nodes_filtered(
        &self,
        kind: Option<&str>,
        revision: Option<i64>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> impl Future<Output = Result<Vec<Node>, StoreError>> + Send {
        async move {
            let mut nodes = self.nodes_at(revision).await?;
            if let Some(kind) = kind {
                nodes.retain(|n| n.kind == kind);
            }
            let skip = offset.unwrap_or(0);
            let iter = nodes.into_iter().skip(skip);
            let out: Vec<Node> = match limit {
                Some(cap) => iter.take(cap).collect(),
                None => iter.collect(),
            };
            Ok(out)
        }
    }

    fn list_edges_filtered(
        &self,
        kind: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        revision: Option<i64>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        async move {
            let mut edges = self.edges_at(revision).await?;
            if let Some(kind) = kind {
                edges.retain(|e| e.kind == kind);
            }
            if let Some(from) = from {
                edges.retain(|e| e.from == from);
            }
            if let Some(to) = to {
                edges.retain(|e| e.to == to);
            }
            let skip = offset.unwrap_or(0);
            let iter = edges.into_iter().skip(skip);
            let out: Vec<Edge> = match limit {
                Some(cap) => iter.take(cap).collect(),
                None => iter.collect(),
            };
            Ok(out)
        }
    }

    fn graph_stats(&self) -> impl Future<Output = Result<GraphStats, StoreError>> + Send {
        async move {
            let mut stats = GraphStats {
                revision: self.graph_revision().await?.unwrap_or(0),
                ..GraphStats::default()
            };
            for node in self.nodes_at(None).await? {
                stats.nodes = stats.nodes.saturating_add(1);
                if node.kind.is_empty() {
                    stats.untyped_nodes = stats.untyped_nodes.saturating_add(1);
                }
                let text = |key: &str| {
                    let val = node.properties.get(key).and_then(Value::as_str);
                    val.map(str::trim).filter(|s| !s.is_empty())
                };
                let retracted =
                    text("supersessionCause").is_some() && text("supersededBy").is_none();
                if let Some(status) = text("status")
                    .filter(|_| !retracted)
                    .and_then(crate::core::types::MemoryStatus::parse)
                {
                    *stats
                        .node_statuses
                        .entry(status.as_str().to_owned())
                        .or_insert(0) += 1;
                }
                *stats.node_types.entry(node.kind).or_insert(0) += 1;
            }
            for edge in self.edges_at(None).await? {
                stats.edges = stats.edges.saturating_add(1);
                *stats.edge_types.entry(edge.kind).or_insert(0) += 1;
            }
            Ok(stats)
        }
    }

    fn graph_gc(
        &self,
        vocab: &Vocabulary,
        dry_run: bool,
    ) -> impl Future<Output = Result<GraphGcReport, StoreError>> + Send {
        let _ = (vocab, dry_run);
        std::future::ready(Err(StoreError::message(
            "graph gc is not supported by this backend",
        )))
    }

    fn node_kinds(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, String>, StoreError>> + Send {
        let _ = ids;
        std::future::ready(Ok(BTreeMap::new()))
    }

    fn edges_touching(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        let _ = ids;
        std::future::ready(Ok(Vec::new()))
    }

    fn nodes_by_types(
        &self,
        kinds: &[String],
    ) -> impl Future<Output = Result<Vec<Node>, StoreError>> + Send {
        async move {
            if kinds.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .nodes_at(None)
                .await?
                .into_iter()
                .filter(|n| n.content.is_none() && kinds.iter().any(|k| k == &n.kind))
                .collect())
        }
    }

    fn nodes_by_ids(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<Node>, StoreError>> + Send {
        async move {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .nodes_at(None)
                .await?
                .into_iter()
                .filter(|n| ids.iter().any(|id| id == &n.id))
                .collect())
        }
    }

    fn latest_nodes_by_ids(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<(Node, bool)>, StoreError>> + Send {
        async move {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .nodes_by_ids(ids)
                .await?
                .into_iter()
                .map(|n| (n, false))
                .collect())
        }
    }

    fn edges_from_types(
        &self,
        srcs: &[String],
        kinds: &[String],
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        async move {
            if srcs.is_empty() || kinds.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .edges_touching(srcs)
                .await?
                .into_iter()
                .filter(|e| srcs.iter().any(|s| s == &e.from) && kinds.iter().any(|k| k == &e.kind))
                .collect())
        }
    }

    fn edges_to_types(
        &self,
        dsts: &[String],
        kinds: &[String],
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        async move {
            if dsts.is_empty() || kinds.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .edges_touching(dsts)
                .await?
                .into_iter()
                .filter(|e| dsts.iter().any(|d| d == &e.to) && kinds.iter().any(|k| k == &e.kind))
                .collect())
        }
    }

    fn composite_step_edges(
        &self,
        root_ids: &[String],
        entry_edges: &[String],
        sequence_edges: &[String],
        max_depth: usize,
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        async move {
            if root_ids.is_empty() || entry_edges.is_empty() || max_depth == 0 {
                return Ok(Vec::new());
            }
            let mut out = self.edges_from_types(root_ids, entry_edges).await?;
            if sequence_edges.is_empty() || out.is_empty() || max_depth <= 1 {
                return Ok(out);
            }
            let mut seen_edges: std::collections::HashSet<String> =
                out.iter().map(|e| e.id.clone()).collect();
            let mut discovered: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut frontier: Vec<String> = Vec::new();
            for edge in &out {
                if discovered.insert(edge.to.clone()) {
                    frontier.push(edge.to.clone());
                }
            }
            let mut depth = 1usize;
            while !frontier.is_empty() && depth < max_depth {
                let next_edges = self.edges_from_types(&frontier, sequence_edges).await?;
                let mut next_frontier = Vec::new();
                for edge in next_edges {
                    if discovered.insert(edge.to.clone()) {
                        next_frontier.push(edge.to.clone());
                    }
                    if seen_edges.insert(edge.id.clone()) {
                        out.push(edge);
                    }
                }
                frontier = next_frontier;
                depth += 1;
            }
            out.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(out)
        }
    }

    fn record_recall_event(
        &self,
        event: &RecallEventRecord,
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = event;
        std::future::ready(Ok(()))
    }

    fn prune_recall_events(
        &self,
        older_than_iso: &str,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send {
        let _ = older_than_iso;
        std::future::ready(Ok(0))
    }

    fn playbook_recall_agents(
        &self,
        playbook_ids: &[String],
        since_iso: &str,
    ) -> impl Future<Output = Result<BTreeMap<String, Vec<String>>, StoreError>> + Send {
        let _ = (playbook_ids, since_iso);
        std::future::ready(Ok(BTreeMap::new()))
    }

    fn reuse_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
        limit: usize,
        skip_flows: bool,
    ) -> impl Future<Output = Result<Option<ReuseMetricsAggregate>, StoreError>> + Send {
        let _ = (since_iso, workspace, limit, skip_flows);
        std::future::ready(Ok(None))
    }

    fn recall_events_since(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> impl Future<Output = Result<Vec<StoredRecallEvent>, StoreError>> + Send {
        let _ = (since_iso, workspace);
        std::future::ready(Ok(Vec::new()))
    }

    fn injection_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> impl Future<Output = Result<InjectionMetrics, StoreError>> + Send {
        let _ = (since_iso, workspace);
        std::future::ready(Ok(InjectionMetrics::default()))
    }

    fn injection_quality(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> impl Future<Output = Result<Vec<SessionInjectionQuality>, StoreError>> + Send {
        let _ = (since_iso, workspace);
        std::future::ready(Ok(Vec::new()))
    }

    fn record_graph_event(
        &self,
        event: &GraphEventWrite,
    ) -> impl Future<Output = Result<GraphEventRecord, StoreError>> + Send {
        let out = GraphEventRecord {
            id: 0,
            at: event.at_iso.clone(),
            kind: event.kind.clone(),
            actor: event.actor.clone(),
            agent: event.agent.clone(),
            session_key: event.session_key.clone(),
            workspace: event.workspace.clone(),
            targets: event.targets.clone(),
            payload: event.payload.clone(),
        };
        std::future::ready(Ok(out))
    }

    fn list_graph_events(
        &self,
        query: &GraphEventQuery,
    ) -> impl Future<Output = Result<Vec<GraphEventRecord>, StoreError>> + Send {
        let _ = query;
        std::future::ready(Ok(Vec::new()))
    }

    fn prune_graph_events(
        &self,
        older_than_iso: &str,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send {
        let _ = older_than_iso;
        std::future::ready(Ok(0))
    }

    fn source_nodes(
        &self,
        ids: &[String],
        radius: i64,
    ) -> impl Future<Output = Result<Vec<SourceNode>, StoreError>> + Send {
        let _ = (ids, radius);
        std::future::ready(Ok(Vec::new()))
    }

    fn add_node(&self, node: Node) -> impl Future<Output = Result<Node, StoreError>> + Send {
        let _ = node;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    fn set_node(&self, node: &Node) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = node;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    fn set_nodes_batch(
        &self,
        nodes: &[Node],
    ) -> impl Future<Output = Result<usize, StoreError>> + Send {
        async move {
            let mut updated = 0usize;
            for node in nodes {
                if self.set_node(node).await? {
                    updated += 1;
                }
            }
            Ok(updated)
        }
    }

    fn close_node(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    fn add_edge(&self, edge: Edge) -> impl Future<Output = Result<Edge, StoreError>> + Send {
        let _ = edge;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    fn set_edge(&self, edge: &Edge) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = edge;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    fn close_edge(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    fn upsert_memory_embeddings(
        &self,
        rows: &[MemoryEmbeddingRow],
    ) -> impl Future<Output = Result<usize, StoreError>> + Send {
        let _ = rows;
        std::future::ready(Ok(0))
    }

    fn embedding_stamp(
        &self,
    ) -> impl Future<Output = Result<Option<EmbeddingStamp>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    fn has_embeddings(
        &self,
        model_id: &str,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = model_id;
        std::future::ready(Ok(false))
    }

    fn nearest_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> impl Future<Output = Result<Vec<VectorHit>, StoreError>> + Send {
        let _ = (model_id, query, ids, limit);
        std::future::ready(Ok(Vec::new()))
    }

    fn embedding_cosines(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<VectorHit>, StoreError>> + Send {
        let _ = (model_id, query, ids);
        std::future::ready(Ok(Vec::new()))
    }

    fn nearest_entity_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> impl Future<Output = Result<Vec<EntityVectorHit>, StoreError>> + Send {
        let _ = (model_id, query, limit);
        std::future::ready(Ok(Vec::new()))
    }

    fn load_embeddings(
        &self,
        model_id: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<(String, Vec<f32>)>, StoreError>> + Send {
        let _ = (model_id, ids);
        std::future::ready(Ok(Vec::new()))
    }

    fn sync_vector_column(
        &self,
        limit: usize,
    ) -> impl Future<Output = Result<usize, StoreError>> + Send {
        let _ = limit;
        std::future::ready(Ok(0))
    }

    fn list_pending_embeddings(
        &self,
        model_id: &str,
        changed_after: Option<i64>,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<PendingEmbeddingRow>, StoreError>> + Send {
        let _ = (model_id, changed_after, limit);
        std::future::ready(Ok(Vec::new()))
    }

    fn embedding_stats(
        &self,
        model_id: &str,
    ) -> impl Future<Output = Result<EmbeddingStoreStats, StoreError>> + Send {
        let _ = model_id;
        std::future::ready(Ok(EmbeddingStoreStats::default()))
    }

    fn clear_memory_embeddings(&self) -> impl Future<Output = Result<u64, StoreError>> + Send {
        std::future::ready(Ok(0))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryPatch {
    entries: Vec<(String, Value)>,
}

impl MemoryPatch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        let key = key.into();
        let value = value.into();
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|(entry_key, _)| *entry_key == key)
        {
            slot.1 = value;
            return;
        }
        self.entries.push((key, value));
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }
}

impl From<StoreError> for String {
    fn from(err: StoreError) -> Self {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_persistence_error_keeps_its_cause_and_generic_message() {
        let error = StoreError::Persistence(Box::new(StoreError::message("underlying")));
        assert_eq!(error.to_string(), "Database storage operation failed");
        assert!(error.is_persistence());
        assert!(!StoreError::message("x").is_persistence());
        let cause = std::error::Error::source(&error);
        assert!(cause.is_some(), "the cause must stay reachable for the log");
    }

    #[test]
    fn a_patch_keeps_first_position_and_takes_the_last_value() {
        let mut patch = MemoryPatch::new();
        patch.set("status", "superseded");
        patch.set("b", 1.0);
        patch.set("status", "archived");
        assert_eq!(patch.get("status"), Some(&Value::from("archived")));
        let keys: Vec<&str> = patch.entries().map(|(key, _)| key).collect();
        assert_eq!(keys, ["status", "b"]);
    }
}
