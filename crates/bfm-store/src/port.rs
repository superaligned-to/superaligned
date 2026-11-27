//! The storage seam: the ports every backend implements, the vocabulary they
//! share, and the errors they raise.
//!
//! The seam exists so the conformance lane can run against any backend.
//!
//! **Convention:** the pinned toolchain has no
//! dyn-compatible `async fn` in traits, and `StateStore::with_lock<T>` carries
//! a generic result that a trait object cannot express at all. The ports are
//! therefore native async traits (not object-safe), the conformance lanes are
//! generic over the implementation, and the closed set of runtime backends is
//! dispatched by `registry::AnyStateStore` — adding a backend is a new enum
//! arm, never a new trait object. Every `async fn` is written as
//! `-> impl Future<Output = …> + Send` so the `Send` contract is explicit and
//! the `async_fn_in_trait` lint stays quiet under `-D warnings`.

use bfm_core::log;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};

use bfm_core::graph::build::GraphFacts;
use bfm_core::graph::types::{Edge, Node};
use bfm_core::types::{MemoryFile, MemoryWrite};
use serde_json::Value;

/// Which backend a store is, as `StateStore.kind` is in the Node port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateStoreKind {
    Postgres,
}

impl StateStoreKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            StateStoreKind::Postgres => "postgres",
        }
    }
}

/// Everything a store can refuse with. Messages that the Node implementation
/// emits verbatim are reproduced verbatim, because the contract lanes assert
/// them; raw OS text is the one class that differs.
#[derive(Debug)]
pub enum StoreError {
    /// A refusal with text from the Node implementation.
    Message(String),
    /// Underlying I/O. `io::Error` wording differs from Node's; codes and the
    /// server's own bodies stay contract.
    Io(std::io::Error),
    /// The Node `PersistenceError`: a database-class failure whose cause is
    /// kept for the log while the message stays generic.
    Persistence(Box<StoreError>),
    /// No connection or lock came free in time; the work never ran and a
    /// retry can succeed.
    Busy(String),
}

impl StoreError {
    #[must_use]
    pub fn message(text: impl Into<String>) -> Self {
        StoreError::Message(text.into())
    }

    /// `invalid persistence resource key` — the `resourceKey` refusal.
    #[must_use]
    pub fn invalid_resource_key() -> Self {
        StoreError::message("invalid persistence resource key")
    }

    /// `unsafe ${what}: ${JSON.stringify(value)}` — `assertSafeSegment`.
    #[must_use]
    pub fn unsafe_segment(what: &str, value: &str) -> Self {
        StoreError::message(format!("unsafe {what}: {}", Value::from(value)))
    }

    /// `memory "created" is not an ISO timestamp: ${iso}` — `dayOf`.
    #[must_use]
    pub fn not_iso_timestamp(value: &str) -> Self {
        StoreError::message(format!(
            "memory \"created\" is not an ISO timestamp: {value}"
        ))
    }

    /// `State resource does not exist` — `readStateFile` with `code: ENOENT`.
    #[must_use]
    pub fn state_missing() -> Self {
        StoreError::message("State resource does not exist")
    }

    /// True for the database-class error callers must not swallow when they
    /// degrade a missing log to an empty page (`rethrowPersistenceError`).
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

impl From<bfm_core::frontmatter::FrontmatterParseError> for StoreError {
    fn from(error: bfm_core::frontmatter::FrontmatterParseError) -> Self {
        StoreError::Message(error.to_string())
    }
}

/// `resourceKey`: the one validator every keyed access goes through. A key is
/// relative, free of backslashes, and has no empty, `.` or `..` segment.
pub fn resource_key(key: &str) -> Result<(), StoreError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains('\\')
        || key
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(StoreError::invalid_resource_key());
    }
    Ok(())
}

/// The tail window a backend can hand out when it can seek.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailRead {
    pub text: String,
    /// True when the window begins at the start of the resource, so the caller
    /// knows it has seen everything.
    pub from_start: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ListQuery<'a> {
    pub namespaces: &'a [String],
    pub scope: &'a [String],
    pub entity_ref: Option<&'a str>,
    pub after: Option<&'a str>,
    pub limit: usize,
    pub now_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ListPage {
    pub items: Vec<(String, MemoryFile)>,
    pub has_more: bool,
    pub matched: usize,
}

/// The last `want` bytes of a resource, from its parts newest first (the rows
/// covering them), flagged as the whole resource when nothing older was left
/// unread and it fits in the window.
pub(crate) fn tail_of_parts(parts_newest_first: &[Vec<u8>], want: usize, older: bool) -> TailRead {
    let mut buf: Vec<u8> = Vec::with_capacity(parts_newest_first.iter().map(Vec::len).sum());
    for part in parts_newest_first.iter().rev() {
        buf.extend_from_slice(part);
    }
    let start = buf.len().saturating_sub(want);
    TailRead {
        text: String::from_utf8_lossy(&buf[start..]).into_owned(),
        from_start: !older && buf.len() <= want,
    }
}

/// The storage surface the conformance suites exercise, mirroring
/// `StorageLike`. `write_memory` answers the path the record landed at;
/// `MemoryFile::locator` is the backend-issued relative handle.
pub trait StorageLike: Send + Sync {
    fn ensure_directories(&self) -> impl Future<Output = Result<(), StoreError>> + Send;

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

    /// Reads by a locator this backend itself issued, bypassing the cache.
    fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send;
    /// Scoped by namespace when one is given; never a cross-tenant scan.
    fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send;
    fn list_page(
        &self,
        query: ListQuery<'_>,
    ) -> impl Future<Output = Result<Option<ListPage>, StoreError>> + Send {
        let _ = query;
        async { Ok(None) }
    }

    fn memory_versions(
        &self,
        namespaces: &[String],
    ) -> impl Future<Output = Result<Option<Vec<(String, String)>>, StoreError>> + Send {
        let _ = namespaces;
        async { Ok(None) }
    }

    /// The ids changed between two [`StorageLike::memory_revision`] values,
    /// when this handle knows them all without reading; `None` means scan.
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

    /// Each record's [`GraphFacts`] in `namespaces`, from the rows a database
    /// store writes next to its records. `None` means the store keeps no such
    /// rows and a caller derives the facts from the records it read.
    fn graph_facts(
        &self,
        namespaces: &[String],
    ) -> impl Future<Output = Result<Option<Vec<GraphFacts>>, StoreError>> + Send {
        let _ = namespaces;
        std::future::ready(Ok(None))
    }

    fn graph_facts_by_ids(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Option<Vec<GraphFacts>>, StoreError>> + Send {
        let _ = ids;
        std::future::ready(Ok(None))
    }

    fn current_entity_counts(
        &self,
        namespace: &str,
        now_ms: f64,
    ) -> impl Future<Output = Result<Option<Vec<(String, usize)>>, StoreError>> + Send {
        let _ = (namespace, now_ms);
        async { Ok(None) }
    }

    /// Applies patch entries, removes the `clear` fields outright, and dates an
    /// absent `updated` to the epoch — the Node semantics callers rely on.
    fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send;
    /// Bumps the use counters and nothing else: no version of the record is
    /// written and no revision moves.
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

    /// Counts one recurrence of an existing record; an unknown id is a no-op.
    fn record_recurrence(
        &self,
        id: &str,
        at_iso: &str,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
    /// Deletes the record behind a locator this backend issued, every version
    /// of it; absent is not an error.
    fn remove_memory_file(
        &self,
        locator: &Path,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
    /// Erases every version of `id`, its vectors in every space, and its
    /// derived rows, leaving a content-free tombstone. Answers `true` when the
    /// node existed and was erased.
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
    fn invalidate_memory(&self, id: &str) -> impl Future<Output = Result<(), StoreError>> + Send;

    fn invalidate_cache(&self);

    fn move_memory(
        &self,
        src: &MemoryFile,
        write: MemoryWrite,
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send {
        let _ = (src, write);
        std::future::ready(Ok(None))
    }

    fn current_memory_ids(
        &self,
        namespace: &str,
        ids: &[String],
        now_ms: f64,
    ) -> impl Future<Output = Result<Vec<String>, StoreError>> + Send {
        async move {
            let mut current = Vec::new();
            for id in ids {
                if let Some(file) = self.get_memory_by_id(id, Some(namespace)).await?
                    && bfm_core::temporal::is_current(&file.frontmatter, now_ms)
                {
                    current.push(id.clone());
                }
            }
            Ok(current)
        }
    }

    fn read_stats(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Option<bfm_core::stats::MemoryStats>, StoreError>> + Send {
        let _ = namespace;
        std::future::ready(Ok(None))
    }

    fn write_stats(
        &self,
        namespace: &str,
        row: &bfm_core::stats::MemoryStats,
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = (namespace, row);
        std::future::ready(Ok(()))
    }

    fn rebuild_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> impl Future<Output = Result<bfm_core::stats::MemoryStats, StoreError>> + Send {
        async move {
            let files = self.read_all_memories(Some(namespace)).await?;
            let row = bfm_core::stats::MemoryStats::rebuild(&files, now);
            self.write_stats(namespace, &row).await?;
            Ok(row)
        }
    }

    /// Changes whenever `read_all_memories` could answer differently, except
    /// for the use counters `record_access` and `record_recurrence` bump. `None`
    /// means the backend cannot tell, and a caller must not cache a projection.
    fn memory_revision(&self) -> impl Future<Output = Result<Option<String>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    /// The stored schema version and the one this engine writes. `None` means
    /// the backend keeps no versioned schema.
    fn schema_version(
        &self,
    ) -> impl Future<Output = Result<Option<(i64, i64)>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    /// The graph's numeric revision counter, if supported by this backend.
    fn graph_revision(&self) -> impl Future<Output = Result<Option<i64>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    /// The nodes as they were once `rev` committed, or open versions when `rev` is `None`.
    fn nodes_at(
        &self,
        rev: Option<i64>,
    ) -> impl Future<Output = Result<Vec<Node>, StoreError>> + Send {
        let _ = rev;
        std::future::ready(Ok(Vec::new()))
    }

    /// The edges as they were once `rev` committed, or open versions when `rev` is `None`.
    fn edges_at(
        &self,
        rev: Option<i64>,
    ) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send {
        let _ = rev;
        std::future::ready(Ok(Vec::new()))
    }

    /// Adds a non-record graph node, minting a UUID if `node.id` is empty.
    fn add_node(&self, node: Node) -> impl Future<Output = Result<Node, StoreError>> + Send {
        let _ = node;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    /// Replaces the open version of `node.id`, keeping the prior version as history.
    fn set_node(&self, node: &Node) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = node;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    /// Closes an open graph node and its incident edges.
    fn close_node(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Err(StoreError::message(
            "graph nodes are not supported by this backend",
        )))
    }

    /// Adds a graph edge between two open nodes, minting a UUID if `edge.id` is empty.
    fn add_edge(&self, edge: Edge) -> impl Future<Output = Result<Edge, StoreError>> + Send {
        let _ = edge;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    /// Replaces the open version of `edge.id`, keeping the prior version as history.
    fn set_edge(&self, edge: &Edge) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = edge;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    /// Closes an open graph edge.
    fn close_edge(&self, id: &str) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Err(StoreError::message(
            "graph edges are not supported by this backend",
        )))
    }

    /// Stores `definition` as the next version of projection `name`, unless the
    /// live version already holds it. Answers the live version and whether a
    /// new version was written.
    fn put_projection(
        &self,
        name: &str,
        definition: &Value,
        actor: &str,
    ) -> impl Future<Output = Result<(StoredProjection, bool), StoreError>> + Send {
        let _ = (name, definition, actor);
        std::future::ready(Err(StoreError::message(
            "graph projections are not supported by this backend",
        )))
    }

    /// The live version of projection `name`, or `version` of it when given.
    fn get_projection(
        &self,
        name: &str,
        version: Option<i64>,
    ) -> impl Future<Output = Result<Option<StoredProjection>, StoreError>> + Send {
        let _ = (name, version);
        std::future::ready(Ok(None))
    }

    /// The live version of every projection of the graph, ordered by name.
    fn list_projections(
        &self,
    ) -> impl Future<Output = Result<Vec<StoredProjection>, StoreError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    /// Every version of projection `name`, oldest first, retirements included.
    fn projection_history(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Vec<StoredProjection>, StoreError>> + Send {
        let _ = name;
        std::future::ready(Ok(Vec::new()))
    }

    /// Retires projection `name`, keeping its history. Answers `false` when no
    /// live version exists.
    fn delete_projection(
        &self,
        name: &str,
        actor: &str,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = (name, actor);
        std::future::ready(Err(StoreError::message(
            "graph projections are not supported by this backend",
        )))
    }

    /// Looks up a stored derived community run by its canonical key.
    fn get_community_run_by_key(
        &self,
        run_key: &str,
    ) -> impl Future<Output = Result<Option<StoredCommunityRun>, StoreError>> + Send {
        let _ = run_key;
        std::future::ready(Ok(None))
    }

    /// Looks up a stored derived community run by its run id.
    fn get_community_run(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<StoredCommunityRun>, StoreError>> + Send {
        let _ = id;
        std::future::ready(Ok(None))
    }

    /// Lists stored derived community runs, newest first.
    fn list_community_runs(
        &self,
        limit: i64,
        offset: i64,
    ) -> impl Future<Output = Result<Vec<StoredCommunityRun>, StoreError>> + Send {
        let _ = (limit, offset);
        std::future::ready(Ok(Vec::new()))
    }

    /// Persists a derived community run, its hierarchy levels, and its
    /// node memberships atomically. If a run with the same `run_key` already
    /// exists, returns the existing run with `false`.
    fn save_community_run(
        &self,
        run: &NewCommunityRun,
    ) -> impl Future<Output = Result<(StoredCommunityRun, bool), StoreError>> + Send {
        let _ = run;
        std::future::ready(Err(StoreError::message(
            "community runs are not supported by this backend",
        )))
    }

    /// Deletes a stored derived community run and its cascaded levels and
    /// memberships. Answers `false` when the run does not exist.
    fn delete_community_run(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = id;
        std::future::ready(Err(StoreError::message(
            "community runs are not supported by this backend",
        )))
    }

    /// Returns the stored hierarchy levels of a community run, finest first.
    fn get_community_levels(
        &self,
        run_id: &str,
    ) -> impl Future<Output = Result<Vec<StoredCommunityLevel>, StoreError>> + Send {
        let _ = run_id;
        std::future::ready(Ok(Vec::new()))
    }

    /// Returns membership rows of a community run matching `filter`.
    fn get_community_members(
        &self,
        run_id: &str,
        filter: &CommunityMemberFilter,
    ) -> impl Future<Output = Result<Vec<StoredCommunityMember>, StoreError>> + Send {
        let _ = (run_id, filter);
        std::future::ready(Ok(Vec::new()))
    }

    /// Current derived community storage usage for this graph.
    fn community_storage_usage(
        &self,
    ) -> impl Future<Output = Result<CommunityStorageUsage, StoreError>> + Send {
        std::future::ready(Ok(CommunityStorageUsage::default()))
    }
}

/// One stored version of a named projection of a graph.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredProjection {
    pub name: String,
    pub version: i64,
    pub definition: Value,
    /// Whether this version retired the name.
    pub deleted: bool,
    pub created_at: String,
    pub created_by: Option<String>,
}

/// One stored derived community detection run pinned to a graph revision.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCommunityRun {
    pub id: String,
    pub run_key: String,
    pub revision: i64,
    pub projection_name: Option<String>,
    pub projection_version: Option<i64>,
    pub parameters: Value,
    pub seed: u64,
    pub node_count: i32,
    pub edge_count: i32,
    pub level_count: i32,
    pub capped: bool,
    pub created_at: String,
    pub created_by: Option<String>,
}

/// One hierarchy level of a stored community run.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCommunityLevel {
    pub level: i32,
    pub community_count: i32,
    pub modularity: f64,
}

/// One node's membership in a community at one hierarchy level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCommunityMember {
    pub level: i32,
    pub node_id: String,
    pub community_id: i32,
}

/// Input payload for persisting a new derived community run.
#[derive(Clone, Debug, PartialEq)]
pub struct NewCommunityRun {
    pub id: String,
    pub run_key: String,
    pub revision: i64,
    pub projection_name: Option<String>,
    pub projection_version: Option<i64>,
    pub parameters: Value,
    pub seed: u64,
    pub node_count: i32,
    pub edge_count: i32,
    pub level_count: i32,
    pub capped: bool,
    pub created_by: Option<String>,
    pub levels: Vec<StoredCommunityLevel>,
    pub members: Vec<StoredCommunityMember>,
}

/// Filter for querying stored community memberships.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommunityMemberFilter {
    pub level: Option<i32>,
    pub community_id: Option<i32>,
    pub node_id: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// Current derived community storage footprint for one graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommunityStorageUsage {
    pub runs: i64,
    pub memberships: i64,
}

/// A frontmatter patch: explicit writes in order. `clear` on `update_memory`
/// handles removal, because an absent entry cannot express it — spreading an
/// absent key in ECMAScript leaves the old value standing, and the port keeps
/// that shape rather than inventing an `undefined` sentinel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryPatch {
    entries: Vec<(String, Value)>,
}

impl MemoryPatch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a key: a repeated key keeps its first position and takes the last
    /// value, matching an ECMAScript spread of two objects.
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

/// Durable serialized state and append-only streams. Keys are backend-issued
/// resource IDs (see [`resource_key`]).
pub trait StateStore: Send + Sync {
    fn kind(&self) -> StateStoreKind;

    fn read(&self, key: &str) -> impl Future<Output = Result<Option<String>, StoreError>> + Send;
    fn write(&self, key: &str, body: &str) -> impl Future<Output = Result<(), StoreError>> + Send;
    fn append(&self, key: &str, body: &str) -> impl Future<Output = Result<(), StoreError>> + Send;
    fn remove(&self, key: &str) -> impl Future<Output = Result<(), StoreError>> + Send;
    fn list(&self, prefix: &str) -> impl Future<Output = Result<Vec<String>, StoreError>> + Send;

    /// Whether this backend can seek to the end of a resource. The Node seam
    /// distinguishes "backend has no `readTail`" from "this file could not be
    /// read"; the ledger's windowed reader depends on the difference.
    fn has_read_tail(&self) -> bool {
        false
    }

    /// The last `bytes` of a resource. `Ok(None)` means the resource could not
    /// be read this way (absent, or not seekable); `Err` is a backend failure.
    fn read_tail(
        &self,
        key: &str,
        bytes: usize,
    ) -> impl Future<Output = Result<Option<TailRead>, StoreError>> + Send {
        let _ = (key, bytes);
        std::future::ready(Ok(None))
    }

    /// Whether this backend answers [`stream_bounds`](Self::stream_bounds) and
    /// [`stream_seek`](Self::stream_seek).
    fn has_stream_seek(&self) -> bool {
        false
    }

    /// The lowest and highest sequence a resource holds. A resource written
    /// whole counts as sequence 0, ahead of the entries appended after it.
    fn stream_bounds(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<(i64, i64)>, StoreError>> + Send {
        let _ = key;
        std::future::ready(Ok(None))
    }

    /// Up to `limit` parts of a resource with a sequence of at least `from`,
    /// in sequence order.
    fn stream_seek(
        &self,
        key: &str,
        from: i64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<(i64, String)>, StoreError>> + Send {
        let _ = (key, from, limit);
        std::future::ready(Ok(Vec::new()))
    }

    /// How many entries a resource holds in its stream.
    fn stream_count(&self, key: &str) -> impl Future<Output = Result<u64, StoreError>> + Send {
        let _ = key;
        std::future::ready(Ok(0))
    }

    /// The sequence of the `n`th entry, counting from zero in sequence order.
    fn stream_nth(
        &self,
        key: &str,
        n: u64,
    ) -> impl Future<Output = Result<Option<i64>, StoreError>> + Send {
        let _ = (key, n);
        std::future::ready(Ok(None))
    }

    /// Replaces the body of each listed entry in place, in one transaction. An
    /// empty body removes the entry. Entries keep their sequence, so a reader
    /// that seeks by sequence is unaffected.
    fn stream_replace_many(
        &self,
        key: &str,
        entries: &[(i64, String)],
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = (key, entries);
        std::future::ready(Err(StoreError::message("stream rewrite is not supported")))
    }

    /// Changes after every committed mutation; used to invalidate derived
    /// indexes across replicas.
    fn revision(&self) -> impl Future<Output = Result<String, StoreError>> + Send;

    /// Only memory and entity-alias changes invalidate search/graph
    /// projections; a backend that cannot tell answers `None` and the caller
    /// falls back to `revision`.
    fn projection_revision(
        &self,
    ) -> impl Future<Output = Result<Option<String>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    /// Serializes read/modify/write operations for one key: the PostgreSQL
    /// backend takes an advisory lock inside a transaction.
    fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> impl Future<Output = T> + Send
    where
        T: Send + LockFailed,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send;

    fn close(&self) -> impl Future<Output = Result<(), StoreError>> + Send;
}

/// What a locked operation answers when the lock itself could not be taken,
/// such as an exhausted connection pool: the work never ran.
pub trait LockFailed {
    fn lock_failed(err: StoreError) -> Self;
}

impl<X, E: From<StoreError>> LockFailed for Result<X, E> {
    fn lock_failed(err: StoreError) -> Self {
        Err(err.into())
    }
}

/// Background passes with no error channel skip the round and say so.
pub fn skipped_round(err: &StoreError) {
    log::warn(
        "store",
        "state lock unavailable, round skipped",
        &[("error", Value::String(err.to_string()))],
    );
}

impl LockFailed for () {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
    }
}

impl LockFailed for bool {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        false
    }
}

impl LockFailed for u64 {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        0
    }
}

impl<X> LockFailed for Option<X> {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        None
    }
}

impl From<StoreError> for String {
    fn from(err: StoreError) -> Self {
        err.to_string()
    }
}

/// Disposable storage acceleration. Callers own namespace isolation and
/// revision keys.
pub trait Cache: Send + Sync {
    fn get(&self, key: &str) -> impl Future<Output = Option<String>> + Send;
    fn set(&self, key: &str, value: &str) -> impl Future<Output = ()> + Send;
    fn delete(&self, key: &str) -> impl Future<Output = ()> + Send;
    fn close(&self) -> impl Future<Output = ()> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_keys_are_relative_and_segment_clean() {
        for key in ["state/settings.json", "events/log.jsonl", "a", "a/b/c"] {
            assert!(resource_key(key).is_ok(), "{key} should be accepted");
        }
        for key in [
            "",
            "/absolute",
            "a\\b",
            "..",
            "../escape",
            "a/../b",
            "a/./b",
            "a//b",
            "a/",
            "./a",
        ] {
            let error = match resource_key(key) {
                Ok(()) => panic!("{key:?} should be refused"),
                Err(error) => error,
            };
            assert_eq!(error.to_string(), "invalid persistence resource key");
        }
    }

    #[test]
    fn refusal_messages_are_the_node_texts() {
        assert_eq!(
            StoreError::unsafe_segment("memory id", "../../escape").to_string(),
            "unsafe memory id: \"../../escape\""
        );
        assert_eq!(
            StoreError::not_iso_timestamp("yesterday").to_string(),
            "memory \"created\" is not an ISO timestamp: yesterday"
        );
        assert_eq!(
            StoreError::state_missing().to_string(),
            "State resource does not exist"
        );
        assert_eq!(
            StoreError::invalid_resource_key().to_string(),
            "invalid persistence resource key"
        );
    }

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
