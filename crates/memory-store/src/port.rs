//! The storage seam: the ports every backend implements, the vocabulary they
//! share, and the errors they raise.
//!
//! Ported from `apps/server/src/storage-port.ts`, `apps/server/src/persistence/port.ts`
//! and `apps/server/src/persistence/cache.ts`. The seam
//! already existed in TS precisely so the conformance lane could run against
//! any backend; this module keeps that property in Rust.
//!
//! **Convention chosen for this port:** the pinned toolchain has no
//! dyn-compatible `async fn` in traits, and `StateStore::with_lock<T>` carries
//! a generic result that a trait object cannot express at all. The ports are
//! therefore native async traits (not object-safe), the conformance lanes are
//! generic over the implementation, and the closed set of runtime backends is
//! dispatched by `registry::AnyStateStore` — adding a backend is a new enum
//! arm, never a new trait object. Every `async fn` is written as
//! `-> impl Future<Output = …> + Send` so the `Send` contract is explicit and
//! the `async_fn_in_trait` lint stays quiet under `-D warnings`.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryFile, MemoryWrite};

/// Which backend a store is, as `StateStore.kind` is in the Node port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateStoreKind {
    Filesystem,
    Postgres,
    Sqlite,
}

impl StateStoreKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            StateStoreKind::Filesystem => "filesystem",
            StateStoreKind::Postgres => "postgres",
            StateStoreKind::Sqlite => "sqlite",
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
        StoreError::message(format!(
            "unsafe {what}: {}",
            JsonValue::from(value).to_json_string()
        ))
    }

    /// `memory "created" is not an ISO timestamp: ${iso}` — `dayOf`.
    #[must_use]
    pub fn not_iso_timestamp(value: &str) -> Self {
        StoreError::message(format!(
            "memory \"created\" is not an ISO timestamp: {value}"
        ))
    }

    /// `locator escapes the storage root: ${locator}` — `#absoluteFor`.
    #[must_use]
    pub fn locator_escapes(locator: &str) -> Self {
        StoreError::message(format!("locator escapes the storage root: {locator}"))
    }

    /// `State resource does not exist` — `readStateFile` with `code: ENOENT`.
    #[must_use]
    pub fn state_missing() -> Self {
        StoreError::message("State resource does not exist")
    }

    /// True for the database-class error callers must not swallow when they
    /// degrade a missing journal to an empty page (`rethrowPersistenceError`).
    #[must_use]
    pub fn is_persistence(&self) -> bool {
        matches!(self, StoreError::Persistence(_))
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Message(text) => formatter.write_str(text),
            StoreError::Io(error) => write!(formatter, "{error}"),
            StoreError::Persistence(_) => formatter.write_str("Database storage operation failed"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Message(_) => None,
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

impl From<memory_core::frontmatter::FrontmatterParseError> for StoreError {
    fn from(error: memory_core::frontmatter::FrontmatterParseError) -> Self {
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
    pub counts: Vec<(String, usize)>,
}

/// The last `want` bytes of `buf` (the rows covering them), flagged as the
/// whole resource when its `total` fits in the window.
pub(crate) fn tail_of(buf: &[u8], want: usize, total: i64) -> TailRead {
    let start = buf.len().saturating_sub(want);
    TailRead {
        text: String::from_utf8_lossy(&buf[start..]).into_owned(),
        from_start: u64::try_from(total).unwrap_or(0) <= want as u64,
    }
}

/// The storage surface the conformance suites exercise, mirroring
/// `StorageLike`. `write_memory` answers the absolute path the record landed
/// at, exactly as the Node filesystem backend does; `MemoryFile::locator` is
/// the backend-issued relative handle.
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

    fn with_memory_locks<T, F, Fut>(
        &self,
        ids: &[String],
        work: F,
    ) -> impl Future<Output = T> + Send
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        let _ = ids;
        async move { work().await }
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
    fn archive_candidates(
        &self,
        namespace: &str,
        older_than: &str,
        now: &str,
        protected: &[String],
        limit: usize,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move {
            let now_ms = memory_core::temporal::parse_instant(now).unwrap_or(f64::NAN);
            let cutoff =
                memory_core::temporal::parse_instant(older_than).unwrap_or(f64::NEG_INFINITY);
            Ok(self
                .read_all_memories(Some(namespace))
                .await?
                .into_iter()
                .filter(|file| {
                    let fm = &file.frontmatter;
                    let text = |key| fm.get(key).and_then(JsonValue::as_str);
                    memory_core::temporal::is_current(fm, now_ms)
                        && !memory_core::temporal::is_derived(fm)
                        && !protected
                            .iter()
                            .any(|c| Some(c.as_str()) == text("category"))
                        && !matches!(
                            fm.get("importance")
                                .and_then(|v| v.get("level"))
                                .and_then(JsonValue::as_str),
                            Some("high" | "critical")
                        )
                        && text("lastAccessed")
                            .or_else(|| text("created"))
                            .and_then(memory_core::temporal::parse_instant)
                            .is_some_and(|at| at < cutoff)
                })
                .take(limit)
                .collect())
        }
    }

    fn memories_for_entity(
        &self,
        namespace: &str,
        names: &[String],
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move {
            Ok(self
                .read_all_memories(Some(namespace))
                .await?
                .into_iter()
                .filter(|m| {
                    m.frontmatter
                        .get("entityRef")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|name| {
                            names.iter().any(|n| {
                                memory_core::entity_alias::normalize_entity(n)
                                    == memory_core::entity_alias::normalize_entity(name)
                            })
                        })
                })
                .collect())
        }
    }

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

    fn current_entity_counts(
        &self,
        namespace: &str,
        now_ms: f64,
    ) -> impl Future<Output = Result<Option<Vec<(String, usize)>>, StoreError>> + Send {
        let _ = (namespace, now_ms);
        async { Ok(None) }
    }

    fn supersession_candidates(
        &self,
        namespace: &str,
        names: &[String],
        attributes: &JsonValue,
    ) -> impl Future<Output = Result<Vec<MemoryFile>, StoreError>> + Send {
        async move {
            let signature = |value: &JsonValue| {
                let mut entries = value.as_object().unwrap_or(&[]).to_vec();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                JsonValue::Object(entries).to_json_string()
            };
            let expected = signature(attributes);
            Ok(self
                .memories_for_entity(namespace, names)
                .await?
                .into_iter()
                .filter(|m| {
                    m.frontmatter
                        .get("structuredAttributes")
                        .is_some_and(|a| signature(a) == expected)
                })
                .collect())
        }
    }

    /// Applies patch entries, removes the `clear` fields outright, and dates an
    /// absent `updated` to the epoch — the Node semantics callers rely on.
    fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> impl Future<Output = Result<Option<MemoryFile>, StoreError>> + Send;
    /// Bumps the use counters and nothing else.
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
    /// Deletes the file behind a locator this backend issued; absent is not an error.
    fn remove_memory_file(
        &self,
        locator: &Path,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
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
                    && memory_core::temporal::is_current(&file.frontmatter, now_ms)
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
    ) -> impl Future<Output = Result<Option<memory_core::stats::MemoryStats>, StoreError>> + Send
    {
        let _ = namespace;
        std::future::ready(Ok(None))
    }

    fn write_stats(
        &self,
        namespace: &str,
        row: &memory_core::stats::MemoryStats,
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = (namespace, row);
        std::future::ready(Ok(()))
    }

    fn rebuild_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> impl Future<Output = Result<memory_core::stats::MemoryStats, StoreError>> + Send {
        async move {
            let files = self.read_all_memories(Some(namespace)).await?;
            let row = memory_core::stats::MemoryStats::rebuild(&files, now);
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
}

/// Carries the static half of the contract (`clearAllStaticCaches`), so the
/// conformance lane receives a factory value and never names a concrete class.
pub trait StorageFactory: Send + Sync {
    type Storage: StorageLike;
    fn create(&self, base_dir: &Path) -> Self::Storage;
    fn clear_all_static_caches(&self);
}

/// A frontmatter patch: explicit writes in order. `clear` on `update_memory`
/// handles removal, because an absent entry cannot express it — spreading an
/// absent key in ECMAScript leaves the old value standing, and the port keeps
/// that shape rather than inventing an `undefined` sentinel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryPatch {
    entries: Vec<(String, JsonValue)>,
}

impl MemoryPatch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a key: a repeated key keeps its first position and takes the last
    /// value, matching an ECMAScript spread of two objects.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<JsonValue>) {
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
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &JsonValue)> {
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

    /// Serializes read/modify/write operations for one key. Backend-specific:
    /// the filesystem backend queues in-process work per resolved path, the
    /// PostgreSQL backend takes an advisory lock inside a transaction.
    fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> impl Future<Output = T> + Send
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send;

    fn close(&self) -> impl Future<Output = Result<(), StoreError>> + Send;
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
            StoreError::locator_escapes("../../etc/passwd").to_string(),
            "locator escapes the storage root: ../../etc/passwd"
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
        assert_eq!(patch.get("status"), Some(&JsonValue::from("archived")));
        let keys: Vec<&str> = patch.entries().map(|(key, _)| key).collect();
        assert_eq!(keys, ["status", "b"]);
    }
}
