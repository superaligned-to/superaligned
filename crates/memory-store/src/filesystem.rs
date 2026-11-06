//! The filesystem backend: the memory tree (`FsStorage`) and the durable
//! state store (`FilesystemStateStore`), matching
//! `apps/server/src/storage.ts` and `apps/server/src/persistence/filesystem.ts`.
//!
//! Byte-for-byte behavior worth naming, because the cross-implementation tests
//! assert it:
//!
//! - Locators are relative and always forward-slashed; the writer's own cache
//!   holds the *trimmed* body while the hash is taken over the raw body.
//! - Every mutation goes through a UUID-suffixed temp file and a rename.
//! - `update_memory` re-reads the record under the per-id lock, so a patch
//!   merges over what is on disk at write time, and an absent `updated` dates
//!   the record to the epoch exactly as the Node implementation does.
//! - The per-key lock is re-entrant for one task, mirroring the Node
//!   `AsyncLocalStorage` held-set: a nested acquisition of a lock the task
//!   already holds runs inline instead of deadlocking. A `tokio::spawn`ed
//!   task does **not** inherit the set (Node's context does inherit into
//!   child async resources), so spawned work must not re-enter a lock its
//!   parent holds.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use memory_core::content_hash::ContentHashIndex;
use memory_core::frontmatter::{parse_memory, serialize_memory};
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::namespaces::encode_namespace;
use memory_core::types::{MemoryFile, MemoryWrite};

use crate::atomic::atomic_write_file;
use crate::locator::{
    MEMORIES_DIR, js_path_cmp, locator_to_absolute, memory_locator_for, path_to_locator,
    resolve_path,
};
use crate::port::{
    MemoryPatch, StateStore, StateStoreKind, StorageFactory, StorageLike, StoreError, TailRead,
    resource_key,
};

tokio::task_local! {
    /// Lock ids the current task already holds; the AsyncLocalStorage analog.
    static HELD_LOCKS: RefCell<HashSet<String>>;
}

/// Per-id async gates shared by the memory chains and the state store. Ids are
/// opaque strings; entries are dropped once they settle and nothing waits.
struct LockTable {
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl LockTable {
    fn new() -> Self {
        Self {
            gates: Mutex::new(HashMap::new()),
        }
    }

    fn lock_gates(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
        match self.gates.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn held(id: &str) -> bool {
        HELD_LOCKS
            .try_with(|held| held.borrow().contains(id))
            .unwrap_or(false)
    }

    async fn with_locks<T, F, Fut>(&self, ids: &[String], work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        let mut keys = ids
            .iter()
            .filter(|id| !Self::held(id))
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        let gates = {
            let mut held = self.lock_gates();
            keys.iter()
                .map(|id| (id.clone(), Arc::clone(held.entry(id.clone()).or_default())))
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::new();
        for (_, gate) in &gates {
            guards.push(Arc::clone(gate).lock_owned().await);
        }
        let mut next = HELD_LOCKS
            .try_with(|held| held.borrow().clone())
            .unwrap_or_default();
        next.extend(keys);
        let result = HELD_LOCKS.scope(RefCell::new(next), work()).await;
        drop(guards);
        let mut held = self.lock_gates();
        for (id, gate) in gates {
            if Arc::strong_count(&gate) <= 2 {
                held.remove(&id);
            }
        }
        result
    }

    async fn with_lock<T, F, Fut>(&self, id: &str, work: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if Self::held(id) {
            return work().await;
        }
        let gate = {
            let mut gates = self.lock_gates();
            Arc::clone(gates.entry(id.to_owned()).or_default())
        };
        let guard = gate.lock().await;
        let next = HELD_LOCKS
            .try_with(|held| {
                let mut next = held.borrow().clone();
                next.insert(id.to_owned());
                next
            })
            .unwrap_or_else(|_| {
                let mut set = HashSet::new();
                set.insert(id.to_owned());
                set
            });
        let result = HELD_LOCKS.scope(RefCell::new(next), work()).await;
        drop(guard);
        {
            let mut gates = self.lock_gates();
            // Gate references: this table and our local handle. Anything more
            // is a waiter, and removing the entry under a waiter would let a
            // third caller run concurrently with it.
            if gates
                .get(id)
                .is_some_and(|gate| Arc::strong_count(gate) <= 2)
            {
                gates.remove(id);
            }
        }
        result
    }
}

static LOCKS: std::sync::LazyLock<LockTable> = std::sync::LazyLock::new(LockTable::new);

/// The per-key, task-reentrant in-process lock, shared with the SQLite state
/// store so both backends serialize `with_lock` work the same way.
pub(crate) async fn with_key_lock<T, F, Fut>(id: &str, work: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    LOCKS.with_lock(id, work).await
}
static CACHES: std::sync::LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<DirCache>>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static REVISIONS: std::sync::LazyLock<Mutex<HashMap<PathBuf, u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_rev() -> u64 {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

#[derive(Default)]
struct DirCache {
    by_id: HashMap<String, MemoryFile>,
    loaded: bool,
    hashes: ContentHashIndex,
    rev: u64,
}

fn caches() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Arc<Mutex<DirCache>>>> {
    match CACHES.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn cache_for(base_dir: &Path) -> Arc<Mutex<DirCache>> {
    let mut caches = caches();
    Arc::clone(caches.entry(base_dir.to_path_buf()).or_insert_with(|| {
        Arc::new(Mutex::new(DirCache {
            rev: next_rev(),
            ..DirCache::default()
        }))
    }))
}

/// The directory cache is a plain lock on purpose: every critical section is
/// synchronous, which is what makes `invalidate_cache` (a synchronous method
/// in the port) able to clear it the moment it is called, exactly as the Node
/// implementation does.
fn lock_dir_cache(cache: &Arc<Mutex<DirCache>>) -> std::sync::MutexGuard<'_, DirCache> {
    match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn clear_all_static_caches() {
    caches().clear();
}

fn bump_revision(root: &Path) {
    let mut revisions = match REVISIONS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *revisions.entry(root.to_path_buf()).or_insert(0) += 1;
}

fn revision_of(root: &Path) -> String {
    let revisions = match REVISIONS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    revisions.get(root).copied().unwrap_or(0).to_string()
}

fn memory_lock_id(base_dir: &Path, id: &str) -> String {
    format!("{}\u{0}{id}", base_dir.display())
}

fn state_lock_id(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Recursive `.md` walk for the memory tree. The Node walk swallows every
/// directory error (a missing namespace directory is simply empty) while file
/// reads still surface; this keeps that split.
async fn walk_markdown(dir: &Path) -> Vec<PathBuf> {
    let mut acc = Vec::new();
    walk_markdown_into(dir, &mut acc).await;
    acc
}

fn walk_markdown_into<'a>(
    dir: &'a Path,
    acc: &'a mut Vec<PathBuf>,
) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(_) => return,
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) | Err(_) => return,
            };
            let path = entry.path();
            let Ok(metadata) = tokio::fs::symlink_metadata(&path).await else {
                continue;
            };
            if metadata.is_dir() {
                walk_markdown_into(&path, acc).await;
            } else if metadata.is_file()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".md"))
            {
                acc.push(path);
            }
        }
    })
}

/// The recursive keyed walk `StateStore::list` uses: `ENOENT` is an empty
/// directory, everything else surfaces.
fn walk_state_files<'a>(
    dir: &'a Path,
    key: &'a str,
    acc: &'a mut Vec<String>,
) -> std::pin::Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_key = if key.is_empty() {
                name
            } else {
                format!("{key}/{name}")
            };
            let metadata = tokio::fs::symlink_metadata(&entry.path()).await?;
            if metadata.is_dir() {
                walk_state_files(&entry.path(), &child_key, acc).await?;
            } else if metadata.is_file() {
                acc.push(child_key);
            }
        }
    })
}

/// The filesystem memory store.
pub struct FsStorage {
    base_dir: PathBuf,
}

impl FsStorage {
    #[must_use]
    pub fn new(base_dir: &Path) -> Self {
        Self {
            base_dir: resolve_path(base_dir),
        }
    }

    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    fn absolute_for(&self, locator: &Path) -> Result<PathBuf, StoreError> {
        locator_to_absolute(&self.base_dir, locator)
    }

    fn locator_for(&self, absolute: &Path) -> String {
        path_to_locator(&self.base_dir, absolute)
    }

    /// Loads every `.md` file into `cache` once. The caller captures the cache
    /// handle once and reads through the *same* handle afterwards: a
    /// concurrent `clear_all_static_caches` (boot-time in Node, which is
    /// single-threaded) may orphan this handle, but the call still answers
    /// from the disk it just walked. Parse errors surface with the reading
    /// that caused them, as in Node.
    async fn load(&self, cache: &Arc<Mutex<DirCache>>) -> Result<(), StoreError> {
        {
            let mut guard = lock_dir_cache(cache);
            if guard.loaded {
                return Ok(());
            }
            guard.by_id.clear();
            guard.hashes.clear();
        }
        let mut files = walk_markdown(&self.base_dir).await;
        files.sort_by(|left, right| js_path_cmp(left, right));
        let mut loaded: Vec<(String, MemoryFile)> = Vec::with_capacity(files.len());
        for file in &files {
            let raw = tokio::fs::read_to_string(file).await?;
            let parsed = parse_memory(&raw)?;
            let id = parsed
                .frontmatter
                .id()
                .ok_or_else(|| StoreError::message("memory \"id\" is not a string"))?
                .to_owned();
            loaded.push((
                id,
                MemoryFile {
                    locator: self.locator_for(file),
                    frontmatter: parsed.frontmatter,
                    content: parsed.content,
                },
            ));
        }
        let mut guard = lock_dir_cache(cache);
        for (id, file) in loaded {
            guard.hashes.add(&id, &file.content);
            guard.by_id.insert(id, file);
        }
        guard.loaded = true;
        Ok(())
    }

    async fn stats_delta(
        &self,
        before: Option<&MemoryFile>,
        after: Option<&MemoryFile>,
    ) -> Result<(), StoreError> {
        let ns = after
            .or(before)
            .and_then(|file| file.frontmatter.get("namespace"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let target = self.base_dir.join(crate::stats::key(ns));
        LOCKS
            .with_lock(&target.to_string_lossy(), || async {
                let raw = match tokio::fs::read_to_string(&target).await {
                    Ok(raw) => raw,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => return Err(StoreError::from(err)),
                };
                let mut stats = crate::stats::decode(&raw)?;
                stats.apply(before, after, crate::stats::now_ms());
                atomic_write_file(&target, &crate::stats::encode(&stats)?).await
            })
            .await
    }

    /// The unlocked half of `update_memory`; callers already on the id's chain
    /// use this.
    async fn update_memory_unlocked(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
        bump: bool,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let gate = format!("stats-memories:{}", self.base_dir.display());
        LOCKS
            .with_lock(&gate, || async {
                let Some(existing) = self.get_memory_by_id(id, None).await? else {
                    return Ok(None);
                };
                let mut merged = existing.frontmatter.clone();
                for (key, value) in patch.entries() {
                    merged.set(key, value.clone());
                }
                if let Some(id_value) = existing.frontmatter.get("id") {
                    merged.set("id", id_value.clone());
                }
                // The Node implementation dates an absent patch `updated` to the
                // epoch; the callers that care pass the current value explicitly.
                let updated = patch
                    .get("updated")
                    .cloned()
                    .unwrap_or_else(|| JsonValue::from("1970-01-01T00:00:00.000Z"));
                merged.set("updated", updated);
                for field in clear {
                    merged.remove(field);
                }
                let absolute = self.absolute_for(Path::new(&existing.locator))?;
                atomic_write_file(&absolute, &serialize_memory(&merged, &existing.content)).await?;
                let updated_file = MemoryFile {
                    locator: existing.locator.clone(),
                    frontmatter: merged,
                    content: existing.content.clone(),
                };
                self.stats_delta(Some(&existing), Some(&updated_file))
                    .await?;
                let cache = cache_for(&self.base_dir);
                let mut guard = lock_dir_cache(&cache);
                guard.by_id.insert(id.to_owned(), updated_file.clone());
                if bump {
                    guard.rev = next_rev();
                }
                Ok(Some(updated_file))
            })
            .await
    }
}

impl StorageLike for FsStorage {
    async fn with_memory_locks<T, F, Fut>(&self, ids: &[String], work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        let keys = ids
            .iter()
            .map(|id| memory_lock_id(&self.base_dir, id))
            .collect::<Vec<_>>();
        LOCKS
            .with_locks(&keys, || async {
                let gate = format!("stats-memories:{}", self.base_dir.display());
                LOCKS.with_lock(&gate, work).await
            })
            .await
    }

    async fn ensure_directories(&self) -> Result<(), StoreError> {
        tokio::fs::create_dir_all(&self.base_dir).await?;
        Ok(())
    }

    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        let gate = format!("stats-memories:{}", self.base_dir.display());
        LOCKS
            .with_lock(&gate, || async {
                let locator = memory_locator_for(&write.frontmatter)?;
                let target = self.absolute_for(Path::new(&locator))?;
                let before = self.read_memory_by_locator(Path::new(&locator)).await?;
                atomic_write_file(
                    &target,
                    &serialize_memory(&write.frontmatter, &write.content),
                )
                .await?;
                let id = write
                    .frontmatter
                    .id()
                    .ok_or_else(|| StoreError::message("memory \"id\" is not a string"))?;
                let after = MemoryFile {
                    locator,
                    frontmatter: write.frontmatter.clone(),
                    content: js_trim(&write.content).to_owned(),
                };
                self.stats_delta(before.as_ref(), Some(&after)).await?;
                let cache = cache_for(&self.base_dir);
                let mut guard = lock_dir_cache(&cache);
                guard.by_id.insert(id.to_owned(), after);
                guard.hashes.add(id, &write.content);
                guard.rev = next_rev();
                Ok(target)
            })
            .await
    }

    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        if let Some(namespace) = namespace {
            let dir = self
                .base_dir
                .join(encode_namespace(namespace))
                .join(MEMORIES_DIR);
            let mut files = walk_markdown(&dir).await;
            files.sort_by(|left, right| js_path_cmp(left, right));
            for target in files {
                let locator = self.locator_for(&target);
                let Some(file) = self.read_memory_by_locator(Path::new(&locator)).await? else {
                    continue;
                };
                if file.frontmatter.id() == Some(id)
                    && file
                        .frontmatter
                        .get("namespace")
                        .and_then(JsonValue::as_str)
                        == Some(namespace)
                {
                    return Ok(Some(file));
                }
            }
            return Ok(None);
        }
        let cache = cache_for(&self.base_dir);
        if let Some(hot) = lock_dir_cache(&cache).by_id.get(id).cloned() {
            return Ok(Some(hot));
        }
        self.load(&cache).await?;
        Ok(lock_dir_cache(&cache).by_id.get(id).cloned())
    }

    async fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let resolved = self.absolute_for(locator)?;
        // As in Node, any unreadable locator answers "absent" rather than an
        // error; a *parse* failure still surfaces.
        let Ok(raw) = tokio::fs::read_to_string(&resolved).await else {
            return Ok(None);
        };
        let parsed = parse_memory(&raw)?;
        Ok(Some(MemoryFile {
            locator: self.locator_for(&resolved),
            frontmatter: parsed.frontmatter,
            content: parsed.content,
        }))
    }

    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let cache = cache_for(&self.base_dir);
        self.load(&cache).await?;
        let mut all: Vec<MemoryFile> = lock_dir_cache(&cache)
            .by_id
            .values()
            .filter(|memory| match namespace {
                None => true,
                Some(namespace) => {
                    memory
                        .frontmatter
                        .get("namespace")
                        .and_then(JsonValue::as_str)
                        == Some(namespace)
                }
            })
            .cloned()
            .collect();
        all.sort_by(|left, right| left.frontmatter.id().cmp(&right.frontmatter.id()));
        Ok(all)
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        LOCKS
            .with_lock(&memory_lock_id(&self.base_dir, id), || {
                self.update_memory_unlocked(id, patch, clear, true)
            })
            .await
    }

    async fn record_access(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        let Some(existing) = self.get_memory_by_id(id, None).await? else {
            return Ok(());
        };
        let frontmatter = &existing.frontmatter;
        // A numeric counter bumps by one; anything else (absent, null, a
        // wrongly-shaped value the writer never produces) restarts at one.
        // Node's implicit `+` coercion would string-concatenate a non-number,
        // which this port deliberately does not reproduce.
        let next = frontmatter
            .get("accessCount")
            .and_then(JsonValue::as_f64)
            .map_or(1.0, |count| count + 1.0);
        let mut patch = MemoryPatch::new();
        patch.set("accessCount", JsonValue::Number(next));
        patch.set("lastAccessed", at_iso.to_owned());
        if let Some(updated) = frontmatter.get("updated") {
            patch.set("updated", updated.clone());
        }
        LOCKS
            .with_lock(&memory_lock_id(&self.base_dir, id), || {
                self.update_memory_unlocked(id, &patch, &[], false)
            })
            .await?;
        Ok(())
    }

    async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        LOCKS
            .with_lock(&memory_lock_id(&self.base_dir, id), || async {
                let Some(existing) = self.get_memory_by_id(id, None).await? else {
                    return Ok(());
                };
                let frontmatter = &existing.frontmatter;
                let previous = frontmatter.get("recurrence");
                // As in `record_access`: a numeric count bumps, anything else
                // starts at one (Node's `+` would concatenate a string).
                let count = previous
                    .and_then(|recurrence| recurrence.get("count"))
                    .and_then(JsonValue::as_f64)
                    .map_or(1.0, |count| count + 1.0);
                let first_seen = previous
                    .and_then(|recurrence| recurrence.get("firstSeen"))
                    .and_then(JsonValue::as_str)
                    .map_or_else(|| at_iso.to_owned(), str::to_owned);
                let last_seen = match previous
                    .and_then(|recurrence| recurrence.get("lastSeen"))
                    .and_then(JsonValue::as_str)
                {
                    Some(previous_last) if previous_last > at_iso => previous_last.to_owned(),
                    _ => at_iso.to_owned(),
                };
                let mut recurrence = JsonValue::Object(Vec::new());
                recurrence.object_insert("count", JsonValue::Number(count));
                recurrence.object_insert("firstSeen", JsonValue::String(first_seen));
                recurrence.object_insert("lastSeen", JsonValue::String(last_seen));
                let mut patch = MemoryPatch::new();
                patch.set("recurrence", recurrence);
                if let Some(updated) = frontmatter.get("updated") {
                    patch.set("updated", updated.clone());
                }
                self.update_memory_unlocked(id, &patch, &[], false)
                    .await
                    .map(|_| ())
            })
            .await
    }

    async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
        let gate = format!("stats-memories:{}", self.base_dir.display());
        LOCKS
            .with_lock(&gate, || async {
                let resolved = self.absolute_for(locator)?;
                let before = self.read_memory_by_locator(locator).await?;
                match tokio::fs::remove_file(&resolved).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                self.stats_delta(before.as_ref(), None).await?;
                let locator_text = locator.to_string_lossy().into_owned();
                let cache = cache_for(&self.base_dir);
                let mut guard = lock_dir_cache(&cache);
                let removed: Vec<String> = guard
                    .by_id
                    .iter()
                    .filter(|(_, file)| file.locator == locator_text)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in removed {
                    guard.by_id.remove(&id);
                    guard.hashes.remove(&id);
                }
                guard.rev = next_rev();
                Ok(())
            })
            .await
    }

    async fn invalidate_memory(&self, id: &str) -> Result<(), StoreError> {
        let cache = cache_for(&self.base_dir);
        let mut guard = lock_dir_cache(&cache);
        guard.by_id.remove(id);
        guard.hashes.remove(id);
        guard.loaded = false;
        guard.rev = next_rev();
        Ok(())
    }

    fn invalidate_cache(&self) {
        let cache = cache_for(&self.base_dir);
        let mut guard = lock_dir_cache(&cache);
        guard.by_id.clear();
        guard.hashes.clear();
        guard.loaded = false;
        guard.rev = next_rev();
    }

    async fn current_memory_ids(
        &self,
        namespace: &str,
        ids: &[String],
        now_ms: f64,
    ) -> Result<Vec<String>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let cache = cache_for(&self.base_dir);
        self.load(&cache).await?;
        let guard = lock_dir_cache(&cache);
        Ok(ids
            .iter()
            .filter(|id| {
                guard.by_id.get(id.as_str()).is_some_and(|file| {
                    file.frontmatter
                        .get("namespace")
                        .and_then(JsonValue::as_str)
                        == Some(namespace)
                        && memory_core::temporal::is_current(&file.frontmatter, now_ms)
                })
            })
            .cloned()
            .collect())
    }

    async fn read_stats(
        &self,
        namespace: &str,
    ) -> Result<Option<memory_core::stats::MemoryStats>, StoreError> {
        match tokio::fs::read_to_string(self.base_dir.join(crate::stats::key(namespace))).await {
            Ok(raw) => crate::stats::decode(&raw).map(Some),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    async fn write_stats(
        &self,
        namespace: &str,
        row: &memory_core::stats::MemoryStats,
    ) -> Result<(), StoreError> {
        let target = self.base_dir.join(crate::stats::key(namespace));
        LOCKS
            .with_lock(&target.to_string_lossy(), || async {
                atomic_write_file(&target, &crate::stats::encode(row)?).await
            })
            .await
    }

    async fn rebuild_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> Result<memory_core::stats::MemoryStats, StoreError> {
        let gate = format!("stats-memories:{}", self.base_dir.display());
        LOCKS
            .with_lock(&gate, || async {
                let files = self.read_all_memories(Some(namespace)).await?;
                let row = memory_core::stats::MemoryStats::rebuild(&files, now);
                self.write_stats(namespace, &row).await?;
                Ok(row)
            })
            .await
    }

    async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
        let cache = cache_for(&self.base_dir);
        let rev = lock_dir_cache(&cache).rev;
        Ok(Some(rev.to_string()))
    }
}

/// The factory value the conformance lane receives, mirroring
/// `fsStorageFactory`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsStorageFactory;

pub const FS_STORAGE_FACTORY: FsStorageFactory = FsStorageFactory;

impl StorageFactory for FsStorageFactory {
    type Storage = FsStorage;

    fn create(&self, base_dir: &Path) -> FsStorage {
        FsStorage::new(base_dir)
    }

    fn clear_all_static_caches(&self) {
        clear_all_static_caches();
    }
}

/// The durable state store: keys are resource IDs under one root.
#[derive(Clone, Debug)]
pub struct FilesystemStateStore {
    root: PathBuf,
}

impl FilesystemStateStore {
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: resolve_path(root),
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, key: &str) -> Result<PathBuf, StoreError> {
        resource_key(key)?;
        let mut path = self.root.clone();
        for part in key.split('/') {
            path.push(part);
        }
        Ok(path)
    }
}

impl StateStore for FilesystemStateStore {
    fn kind(&self) -> StateStoreKind {
        StateStoreKind::Filesystem
    }

    async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        let path = self.path(key)?;
        match tokio::fs::read_to_string(&path).await {
            Ok(body) => Ok(Some(body)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn has_read_tail(&self) -> bool {
        true
    }

    async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        Ok(async {
            // An invalid key answers `None` here where Node would throw; every
            // caller validates through the registry first.
            let path = self.path(key).ok()?;
            let mut handle = tokio::fs::File::open(&path).await.ok()?;
            let size = handle.metadata().await.ok()?.len();
            let start = size.saturating_sub(std::cmp::max(1, bytes as u64));
            use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
            if handle.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                return None;
            }
            let mut buffer = vec![0_u8; (size - start) as usize];
            let mut filled = 0;
            while filled < buffer.len() {
                match handle.read(&mut buffer[filled..]).await {
                    Ok(0) => break,
                    Ok(read) => filled += read,
                    Err(_) => return None,
                }
            }
            Some(TailRead {
                text: String::from_utf8_lossy(&buffer[..filled]).into_owned(),
                from_start: start == 0,
            })
        }
        .await)
    }

    async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        let path = self.path(key)?;
        LOCKS
            .with_lock(&state_lock_id(&path), || async {
                atomic_write_file(&path, body).await?;
                bump_revision(&self.root);
                Ok(())
            })
            .await
    }

    async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        use tokio::io::AsyncWriteExt as _;
        let path = self.path(key)?;
        LOCKS
            .with_lock(&state_lock_id(&path), || async {
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut options = tokio::fs::OpenOptions::new();
                options.append(true).create(true);
                #[cfg(unix)]
                {
                    options.mode(0o600);
                }
                let mut file = options.open(&path).await?;
                file.write_all(body.as_bytes()).await?;
                // tokio buffers; without the flush the bytes are only issued
                // when the handle drops, and a reader in another task (or the
                // same one, immediately) can miss them. See `atomic.rs`.
                file.flush().await?;
                bump_revision(&self.root);
                Ok(())
            })
            .await
    }

    async fn remove(&self, key: &str) -> Result<(), StoreError> {
        let path = self.path(key)?;
        LOCKS
            .with_lock(&state_lock_id(&path), || async {
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                bump_revision(&self.root);
                Ok(())
            })
            .await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        if !prefix.is_empty() {
            let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
            resource_key(trimmed)?;
        }
        let mut keys = Vec::new();
        walk_state_files(&self.root, "", &mut keys).await?;
        keys.retain(|key| key.starts_with(prefix));
        keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        Ok(keys)
    }

    async fn revision(&self) -> Result<String, StoreError> {
        Ok(revision_of(&self.root))
    }

    async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        let id = self
            .path(key)
            .map_or_else(|_| key.to_owned(), |path| state_lock_id(&path));
        LOCKS.with_lock(&id, work).await
    }

    async fn close(&self) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter};

    fn write(id: &str, namespace: &str) -> MemoryWrite {
        MemoryWrite {
            frontmatter: MemoryFrontmatter::new(
                id,
                MemoryCategory::Fact,
                "2026-03-01T00:00:00.000Z",
                "2026-03-01T00:00:00.000Z",
                "test",
                namespace,
            ),
            content: "the staging cluster runs on port 3000".to_owned(),
        }
    }

    #[tokio::test]
    async fn the_state_store_persists_across_instances_and_serializes_appends() {
        let dir = crate::tests_support::temp_dir("nevermem-state-");
        let store = FilesystemStateStore::new(dir.path());
        assert_eq!(store.read("state/settings.json").await.ok().flatten(), None);
        store
            .write("state/settings.json", "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let (first, second, third) = tokio::join!(
            store.append("events/log.jsonl", "{}\n"),
            store.append("events/log.jsonl", "{}\n"),
            store.append("events/log.jsonl", "{}\n"),
        );
        for appended in [first, second, third] {
            appended.unwrap_or_else(|e| panic!("{e}"));
        }
        let log = store
            .read("events/log.jsonl")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_default();
        assert_eq!(log, "{}\n{}\n{}\n");
        assert_eq!(
            FilesystemStateStore::new(dir.path())
                .read("state/settings.json")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            Some("{}".to_owned())
        );
        assert_eq!(
            store.list("state/").await.unwrap_or_else(|e| panic!("{e}")),
            ["state/settings.json"]
        );
        store
            .remove("state/settings.json")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.read("state/settings.json").await.ok().flatten(), None);
        assert!(store.write("../escape", "bad").await.is_err());
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn a_reentrant_acquisition_of_a_held_lock_runs_inline() {
        let dir = crate::tests_support::temp_dir("nevermem-lock-");
        let store = FilesystemStateStore::new(dir.path());
        let outcome = store
            .with_lock("state/settings.json", || async {
                // A nested write of the same key must not deadlock; the Node
                // AsyncLocalStorage held-set is what this mirrors.
                store
                    .with_lock("state/settings.json", || async {
                        store.write("state/settings.json", "{}").await
                    })
                    .await
            })
            .await;
        assert!(outcome.is_ok(), "re-entrant write must succeed");
    }

    #[tokio::test]
    async fn the_memory_revision_moves_on_writes_but_not_on_use_counters() {
        let dir = crate::tests_support::temp_dir("nevermem-memory-revision-");
        let store = FsStorage::new(dir.path());
        let rev = || async {
            store
                .memory_revision()
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .unwrap_or_default()
        };
        let start = rev().await;
        store
            .write_memory(write("mem-0000000a", "team"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let written = rev().await;
        assert_ne!(start, written);
        let at = "2026-03-02T00:00:00.000Z";
        store
            .record_access("mem-0000000a", at)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .record_recurrence("mem-0000000a", at)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(written, rev().await);
        assert_eq!(
            FsStorage::new(dir.path())
                .memory_revision()
                .await
                .ok()
                .flatten(),
            Some(written.clone())
        );
        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        store
            .update_memory("mem-0000000a", &patch, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let updated = rev().await;
        assert_ne!(written, updated);
        store.invalidate_cache();
        assert_ne!(updated, rev().await);
    }

    #[tokio::test]
    async fn the_revision_advances_on_mutations_and_starts_at_zero() {
        let dir = crate::tests_support::temp_dir("nevermem-revision-");
        let store = FilesystemStateStore::new(dir.path());
        assert_eq!(
            store.revision().await.unwrap_or_else(|e| panic!("{e}")),
            "0"
        );
        store
            .write("a", "1")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .append("a", "2")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store.remove("a").await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.revision().await.unwrap_or_else(|e| panic!("{e}")),
            "3"
        );
        // A second instance on the same root shares the counter.
        assert_eq!(
            FilesystemStateStore::new(dir.path())
                .revision()
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            "3"
        );
    }

    #[tokio::test]
    async fn read_tail_reads_the_last_bytes_and_flags_a_whole_file() {
        let dir = crate::tests_support::temp_dir("nevermem-tail-");
        let store = FilesystemStateStore::new(dir.path());
        let body = "line-one\nline-two\nline-three\n";
        store
            .write("events/log.jsonl", body)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let tail = store
            .read_tail("events/log.jsonl", 10)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("a readable file has a tail"));
        // The window starts mid-line and hands back that torn line too; the
        // journal parser skips an unparseable line rather than failing.
        assert_eq!(tail.text, "ine-three\n");
        assert!(!tail.from_start);
        let whole = store
            .read_tail("events/log.jsonl", 10_000)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("a readable file has a tail"));
        assert_eq!(whole.text, body);
        assert!(whole.from_start);
        assert!(matches!(
            store.read_tail("events/missing.jsonl", 10).await,
            Ok(None)
        ));
    }

    #[tokio::test]
    async fn list_only_reports_the_directory_asked_for() {
        let dir = crate::tests_support::temp_dir("nevermem-list-");
        let store = FilesystemStateStore::new(dir.path());
        store
            .write("costs/2026-10.json", "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .write("costs/attempts.jsonl", "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .write("costs/nested/other.json", "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        // `list` is prefix-based across depth, exactly as the Node walk pushes
        // any file whose key starts with the prefix; the registry's
        // `list_state_files` is what narrows to direct children.
        assert_eq!(
            store.list("costs/").await.unwrap_or_else(|e| panic!("{e}")),
            [
                "costs/2026-10.json",
                "costs/attempts.jsonl",
                "costs/nested/other.json"
            ]
        );
        assert_eq!(
            store.list("").await.unwrap_or_else(|e| panic!("{e}")),
            [
                "costs/2026-10.json",
                "costs/attempts.jsonl",
                "costs/nested/other.json"
            ]
        );
        assert!(
            store.list("costs//").await.is_err(),
            "a doubled slash is invalid"
        );
    }

    #[tokio::test]
    async fn a_memory_written_through_one_instance_reads_through_the_next() {
        let dir = crate::tests_support::temp_dir("nevermem-fs-");
        let factory = FS_STORAGE_FACTORY;
        let first = factory.create(dir.path());
        first
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let target = first
            .write_memory(write("mem-1", "default"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            target.starts_with(dir.path()),
            "the writer answers the absolute path"
        );

        first.invalidate_cache();
        let second = factory.create(dir.path());
        let file = second
            .get_memory_by_id("mem-1", None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("the record must survive a cache reset"));
        assert_eq!(file.locator, "default/memories/2026-03-01/mem-1.md");
        assert_eq!(
            file.frontmatter
                .get("namespace")
                .and_then(JsonValue::as_str),
            Some("default")
        );
    }

    #[tokio::test]
    async fn a_namespace_scoped_read_never_sees_another_tenants_record() {
        let dir = crate::tests_support::temp_dir("nevermem-ns-");
        let store = FS_STORAGE_FACTORY.create(dir.path());
        store
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .write_memory(write("mine", "private:alice@example.com"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store
            .write_memory(write("theirs", "default"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let scoped = store
            .read_all_memories(Some("private:alice@example.com"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].frontmatter.id(), Some("mine"));
        assert!(
            store
                .get_memory_by_id("theirs", Some("private:alice@example.com"))
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_none(),
            "a namespace-scoped read must not leak another tenant"
        );
    }

    #[tokio::test]
    async fn an_append_is_readable_as_soon_as_it_resolves() {
        // The audit path appends a line and a later request reads the file; the
        // write must have reached the OS by the time the append resolves, not
        // when the handle drops (see `atomic.rs`).
        let dir = crate::tests_support::temp_dir("nevermem-store-append-visible-");
        let store = FilesystemStateStore::new(dir.path());
        for line in ["first\n", "second\n"] {
            store
                .append("state/audit.jsonl", line)
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            let read = std::fs::read_to_string(dir.path().join("state").join("audit.jsonl"))
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(
                read.ends_with(line),
                "the appended line is not visible: {read:?}"
            );
        }
        let read = std::fs::read_to_string(dir.path().join("state").join("audit.jsonl"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(read, "first\nsecond\n");
    }
}
