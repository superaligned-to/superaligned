//! The storage seam: the ports every backend implements, the vocabulary they
//! share, and the errors they raise.
//!
//! The ports are native async traits (not object-safe). Every `async fn` is
//! written as `-> impl Future<Output = …> + Send` so the `Send` contract is
//! explicit and the `async_fn_in_trait` lint stays quiet under `-D warnings`.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;

use crate::core::entity_alias::AliasEntry;
use crate::core::graph::build::GraphFacts;
use crate::core::graph::types::{Edge, Node};
use crate::core::types::{MemoryFile, MemoryWrite, SourceNode};
use crate::store::vectors::AnyVectorStore;
use serde_json::Value;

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

impl From<crate::core::frontmatter::FrontmatterParseError> for StoreError {
    fn from(error: crate::core::frontmatter::FrontmatterParseError) -> Self {
        StoreError::Message(error.to_string())
    }
}

pub type LockedWork<'a, T> =
    std::pin::Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// The storage surface the conformance suites exercise, mirroring
/// `StorageLike`. `write_memory` answers the path the record landed at;
/// `MemoryFile::locator` is the backend-issued relative handle.
pub trait StorageLike: Send + Sync {
    fn ensure_directories(&self) -> impl Future<Output = Result<(), StoreError>> + Send;

    fn vectors(&self) -> AnyVectorStore;

    fn aliases(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Vec<AliasEntry>, StoreError>> + Send;

    /// The stored outcome of the apply batch with idempotency fingerprint `fp`.
    fn idem_get(&self, fp: &str)
    -> impl Future<Output = Result<Option<String>, StoreError>> + Send;

    fn idem_put(&self, fp: &str, body: &str)
    -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Runs `work` in one transaction holding the advisory lock on `key`.
    fn with_lock<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: LockedWork<'a, T>,
    ) -> LockedWork<'a, T>;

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

    /// Scoped by namespace when one is given; never a cross-tenant scan.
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
            Ok(self
                .read_all_memories(Some(namespace))
                .await?
                .into_iter()
                .filter(|m| m.frontmatter.get(field).and_then(Value::as_str) == Some(val))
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

    /// Each record's [`GraphFacts`] in `ns`, from the rows a database
    /// store writes next to its records. `None` means the store keeps no such
    /// rows and a caller derives the facts from the records it read.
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

    fn source_nodes(
        &self,
        ids: &[String],
        radius: i64,
    ) -> impl Future<Output = Result<Vec<SourceNode>, StoreError>> + Send {
        let _ = (ids, radius);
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

impl From<StoreError> for String {
    fn from(err: StoreError) -> Self {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
