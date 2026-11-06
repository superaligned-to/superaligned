//! The backend registry: resolves a state path to the store bound to it, and
//! carries the closed-set dispatch the ports cannot express as trait objects.
//!
//! Ported from `apps/server/src/persistence/registry.ts`. The
//! Node registry keeps module-level maps: legacy locators aliased to a store
//! (the token file), roots bound to a backend at boot, and auto-created
//! filesystem stores for unbound paths. The port keeps the same shape and the
//! same observable routing:
//!
//! - the most specific bound root wins;
//! - an alias path resolves to `state/tokens.json` in the bound store;
//! - an unbound path gets (or reuses) a filesystem store rooted at its parent
//!   directory.
//!
//! `AnyStateStore` is the closed-set dispatch: the pinned toolchain cannot
//! build a `dyn StateStore` (its `with_lock<T>` is generic), so the backend
//! set is an enum and a new backend is a new arm. The PostgreSQL arm is one
//! such arm.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use crate::filesystem::FilesystemStateStore;
use crate::jobs::{AnyJobQueue, LocalJobs};
use crate::locator::{path_to_locator, resolve_path};
use crate::port::{StateStore, StateStoreKind, StoreError, TailRead};
use crate::postgres::PostgresStateStore;
pub use crate::postgres::detached;
use crate::postgres_jobs::PgJobs;
use crate::sqlite::SqliteStateStore;
use crate::vectors::AnyVectorStore;

/// The closed set of runtime state backends.
pub enum AnyStateStore {
    Filesystem(FilesystemStateStore),
    Postgres(PostgresStateStore),
    Sqlite(SqliteStateStore),
}

impl AnyStateStore {
    #[must_use]
    pub fn kind(&self) -> StateStoreKind {
        match self {
            AnyStateStore::Filesystem(store) => store.kind(),
            AnyStateStore::Postgres(store) => store.kind(),
            AnyStateStore::Sqlite(store) => store.kind(),
        }
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.read(key).await,
            AnyStateStore::Postgres(store) => store.read(key).await,
            AnyStateStore::Sqlite(store) => store.read(key).await,
        }
    }

    pub async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.write(key, body).await,
            AnyStateStore::Postgres(store) => store.write(key, body).await,
            AnyStateStore::Sqlite(store) => store.write(key, body).await,
        }
    }

    pub async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.append(key, body).await,
            AnyStateStore::Postgres(store) => store.append(key, body).await,
            AnyStateStore::Sqlite(store) => store.append(key, body).await,
        }
    }

    pub async fn remove(&self, key: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.remove(key).await,
            AnyStateStore::Postgres(store) => store.remove(key).await,
            AnyStateStore::Sqlite(store) => store.remove(key).await,
        }
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.list(prefix).await,
            AnyStateStore::Postgres(store) => store.list(prefix).await,
            AnyStateStore::Sqlite(store) => store.list(prefix).await,
        }
    }

    #[must_use]
    pub fn has_read_tail(&self) -> bool {
        match self {
            AnyStateStore::Filesystem(store) => store.has_read_tail(),
            AnyStateStore::Postgres(store) => store.has_read_tail(),
            AnyStateStore::Sqlite(store) => store.has_read_tail(),
        }
    }

    pub async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.read_tail(key, bytes).await,
            AnyStateStore::Postgres(store) => store.read_tail(key, bytes).await,
            AnyStateStore::Sqlite(store) => store.read_tail(key, bytes).await,
        }
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.revision().await,
            AnyStateStore::Postgres(store) => store.revision().await,
            AnyStateStore::Sqlite(store) => store.revision().await,
        }
    }

    pub async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.projection_revision().await,
            AnyStateStore::Postgres(store) => store.projection_revision().await,
            AnyStateStore::Sqlite(store) => store.projection_revision().await,
        }
    }

    pub async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        match self {
            AnyStateStore::Filesystem(store) => store.with_lock(key, work).await,
            AnyStateStore::Postgres(store) => store.with_lock(key, work).await,
            AnyStateStore::Sqlite(store) => store.with_lock(key, work).await,
        }
    }

    pub async fn with_lock_result<T, F, Fut>(&self, key: &str, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        match self {
            AnyStateStore::Postgres(store) => store.with_lock_result(key, work).await,
            _ => self.with_lock(key, work).await,
        }
    }

    pub async fn close(&self) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Filesystem(store) => store.close().await,
            AnyStateStore::Postgres(store) => store.close().await,
            AnyStateStore::Sqlite(store) => store.close().await,
        }
    }
}

/// Wraps a database-class failure the way `PersistenceError` does, and leaves
/// filesystem errors as they are. The PostgreSQL arm is what needs this: an
/// unreachable database must stay distinguishable from a missing file.
#[must_use]
pub fn access_error(kind: StateStoreKind, error: StoreError) -> StoreError {
    match kind {
        StateStoreKind::Postgres | StateStoreKind::Sqlite if !error.is_persistence() => {
            StoreError::Persistence(Box::new(error))
        }
        StateStoreKind::Filesystem | StateStoreKind::Postgres | StateStoreKind::Sqlite => error,
    }
}

struct Registry {
    bindings: Vec<(PathBuf, Arc<AnyStateStore>)>,
    aliases: Vec<(PathBuf, Arc<AnyStateStore>)>,
    filesystem: Vec<(PathBuf, Arc<AnyStateStore>)>,
    vectors: Vec<(PathBuf, Arc<AnyVectorStore>)>,
    jobs: Vec<(PathBuf, Arc<AnyJobQueue>, Arc<AnyStateStore>)>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        bindings: Vec::new(),
        aliases: Vec::new(),
        filesystem: Vec::new(),
        vectors: Vec::new(),
        jobs: Vec::new(),
    })
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    match REGISTRY.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The unbind handle `bindStateStore` returns; dropping it (or calling
/// `unbind`) removes the binding, and only if it still points at this store.
pub struct StateBinding {
    root: PathBuf,
    token_path: Option<PathBuf>,
    store: Arc<AnyStateStore>,
    vectors: Option<Arc<AnyVectorStore>>,
}

impl StateBinding {
    /// Removes the binding explicitly; dropping the handle has the same effect.
    pub fn unbind(self) {}
}

impl Drop for StateBinding {
    fn drop(&mut self) {
        let mut registry = registry();
        registry
            .bindings
            .retain(|(root, store)| !(root == &self.root && Arc::ptr_eq(store, &self.store)));
        if let Some(token_path) = &self.token_path {
            registry
                .aliases
                .retain(|(path, store)| !(path == token_path && Arc::ptr_eq(store, &self.store)));
        }
        if let Some(vectors) = &self.vectors {
            registry
                .vectors
                .retain(|(root, v)| !(root == &self.root && Arc::ptr_eq(v, vectors)));
        }
    }
}

/// Binds legacy resource locators to a backend, and the root's vector store
/// when the backend keeps vectors in the database; no directories are
/// created here.
pub fn bind_state_store(
    root: &Path,
    store: AnyStateStore,
    vectors: Option<AnyVectorStore>,
    token_path: Option<&Path>,
) -> StateBinding {
    let resolved = resolve_path(root);
    let store = Arc::new(store);
    let mut registry = registry();
    registry
        .bindings
        .retain(|(existing, _)| existing != &resolved);
    registry
        .bindings
        .push((resolved.clone(), Arc::clone(&store)));
    let token_path = token_path.map(resolve_path);
    if let Some(token_path) = &token_path {
        registry
            .aliases
            .retain(|(existing, _)| existing != token_path);
        registry
            .aliases
            .push((token_path.clone(), Arc::clone(&store)));
    }
    registry
        .vectors
        .retain(|(existing, _)| existing != &resolved);
    let vectors = vectors.map(Arc::new);
    if let Some(v) = &vectors {
        registry.vectors.push((resolved.clone(), Arc::clone(v)));
    }
    StateBinding {
        root: resolved,
        token_path,
        store,
        vectors,
    }
}

/// The vector store bound at the most specific root holding `path`; `None`
/// means vectors live in the filesystem sidecars.
#[must_use]
pub fn vector_store_at(path: &Path) -> Option<Arc<AnyVectorStore>> {
    let resolved = resolve_path(path);
    let registry = registry();
    registry
        .vectors
        .iter()
        .filter(|(root, _)| resolved.starts_with(root))
        .max_by_key(|(root, _)| root.as_os_str().len())
        .map(|(_, v)| Arc::clone(v))
}

/// Resolves a target path to the store that holds it and the resource key
/// inside that store.
#[must_use]
pub fn state_resource(target: &Path) -> (Arc<AnyStateStore>, String) {
    let resolved = resolve_path(target);
    let mut registry = registry();
    if let Some((_, store)) = registry.aliases.iter().find(|(path, _)| path == &resolved) {
        return (Arc::clone(store), "state/tokens.json".to_owned());
    }
    // The most specific bound root wins, exactly as the Node lookup sorts
    // roots by descending length.
    let mut best: Option<(PathBuf, Arc<AnyStateStore>)> = None;
    for (root, store) in &registry.bindings {
        if resolved == *root || !resolved.starts_with(root) {
            continue;
        }
        let better = best
            .as_ref()
            .is_none_or(|(best_root, _)| root.as_os_str().len() > best_root.as_os_str().len());
        if better {
            best = Some((root.clone(), Arc::clone(store)));
        }
    }
    if let Some((root, store)) = best {
        return (store, path_to_locator(&root, &resolved));
    }
    let root = resolved
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    let store = registry
        .filesystem
        .iter()
        .find(|(existing, _)| existing == &root)
        .map(|(_, store)| Arc::clone(store))
        .unwrap_or_else(|| {
            let store = Arc::new(AnyStateStore::Filesystem(FilesystemStateStore::new(&root)));
            registry.filesystem.push((root.clone(), Arc::clone(&store)));
            store
        });
    let key = resolved
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    (store, key)
}

pub fn job_queue_at(data_dir: &Path) -> Arc<AnyJobQueue> {
    let path = data_dir.join("state").join("janitor").join("jobs.json");
    let (store, key) = state_resource(&path);
    let mut registry = registry();
    if let Some((_, jobs, _)) = registry
        .jobs
        .iter()
        .find(|(p, _, bound)| p == &path && Arc::ptr_eq(bound, &store))
    {
        return Arc::clone(jobs);
    }
    registry.jobs.retain(|(p, _, _)| p != &path);
    let jobs = Arc::new(match &*store {
        AnyStateStore::Postgres(pg) => AnyJobQueue::Postgres(PgJobs::new(pg.backend())),
        _ => AnyJobQueue::Local(LocalJobs::new(Arc::clone(&store), key)),
    });
    registry.jobs.push((path, Arc::clone(&jobs), store));
    jobs
}

pub async fn read_state(target: &Path) -> Result<Option<String>, StoreError> {
    let (store, key) = state_resource(target);
    store
        .read(&key)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

/// `readStateFile`: a missing resource is an error here, unlike `read_state`.
pub async fn read_state_file(target: &Path) -> Result<String, StoreError> {
    match read_state(target).await? {
        Some(body) => Ok(body),
        None => Err(StoreError::state_missing()),
    }
}

pub async fn write_state_file(target: &Path, body: &str) -> Result<(), StoreError> {
    let (store, key) = state_resource(target);
    store
        .write(&key, body)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

pub async fn append_state_file(target: &Path, body: &str) -> Result<(), StoreError> {
    let (store, key) = state_resource(target);
    store
        .append(&key, body)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

pub async fn remove_state_file(target: &Path) -> Result<(), StoreError> {
    let (store, key) = state_resource(target);
    store
        .remove(&key)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

/// Serializes read/modify/write work for one target behind the backend's lock.
pub async fn with_state_lock<T, F, Fut>(target: &Path, work: F) -> T
where
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = T> + Send,
    T: Send,
{
    let (store, key) = state_resource(target);
    store.with_lock(&key, work).await
}

pub async fn with_state_lock_result<T, F, Fut>(target: &Path, work: F) -> Result<T, StoreError>
where
    T: Send,
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = Result<T, StoreError>> + Send,
{
    let (store, key) = state_resource(target);
    store
        .with_lock_result(&key, work)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

/// Direct children of a directory, as resource keys relative to it.
pub async fn list_state_files(directory: &Path) -> Result<Vec<String>, StoreError> {
    let (store, key) = state_resource(&directory.join("__listing__"));
    let prefix = key
        .strip_suffix("__listing__")
        .map_or_else(String::new, str::to_owned);
    let listed = store
        .list(&prefix)
        .await
        .map_err(|error| access_error(store.kind(), error))?;
    Ok(listed
        .into_iter()
        .filter_map(|item| item.strip_prefix(prefix.as_str()).map(str::to_owned))
        .filter(|item| !item.contains('/'))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unbound_path_gets_a_filesystem_store_at_its_parent_directory() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-");
        let target = dir.path().join("state").join("settings.json");
        write_state_file(&target, "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            read_state(&target).await.unwrap_or_else(|e| panic!("{e}")),
            Some("{}".to_owned())
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("{e}")),
            "{}"
        );
    }

    #[tokio::test]
    async fn a_bound_root_routes_reads_and_writes_through_its_store() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-bound-");
        let store = FilesystemStateStore::new(dir.path());
        let probe = store.clone();
        let binding = bind_state_store(dir.path(), AnyStateStore::Filesystem(store), None, None);
        let target = dir.path().join("state").join("sample.json");
        write_state_file(&target, "bound")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        // The bound store's revision moved; the auto-store for the same disk
        // path would have moved only its own counter.
        assert_eq!(
            probe.revision().await.unwrap_or_else(|e| panic!("{e}")),
            "1"
        );
        drop(binding);
        // After unbinding, a write falls back to the auto-created store while
        // landing on the same path.
        write_state_file(&target, "fallback")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            probe.revision().await.unwrap_or_else(|e| panic!("{e}")),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("{e}")),
            "fallback"
        );
    }

    #[tokio::test]
    async fn a_token_path_alias_resolves_into_the_bound_store() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-alias-");
        let token_path = dir.path().join("elsewhere").join("tokens.json");
        let store = FilesystemStateStore::new(&dir.path().join("data"));
        let binding = bind_state_store(
            &dir.path().join("data"),
            AnyStateStore::Filesystem(store),
            None,
            Some(&token_path),
        );
        write_state_file(&token_path, "aliased")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let landed = dir.path().join("data").join("state").join("tokens.json");
        assert_eq!(
            std::fs::read_to_string(&landed).unwrap_or_else(|e| panic!("{e}")),
            "aliased"
        );
        assert_eq!(
            read_state(&token_path)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            Some("aliased".to_owned())
        );
        drop(binding);
    }

    #[tokio::test]
    async fn the_most_specific_bound_root_wins() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-specific-");
        let outer = FilesystemStateStore::new(dir.path());
        let inner = FilesystemStateStore::new(&dir.path().join("sub"));
        let outer_probe = outer.clone();
        let inner_probe = inner.clone();
        let _outer_binding =
            bind_state_store(dir.path(), AnyStateStore::Filesystem(outer), None, None);
        let _inner_binding = bind_state_store(
            &dir.path().join("sub"),
            AnyStateStore::Filesystem(inner),
            None,
            None,
        );
        let target = dir.path().join("sub").join("state").join("x.json");
        write_state_file(&target, "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            inner_probe
                .revision()
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            "1"
        );
        assert_eq!(
            outer_probe
                .revision()
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            "0"
        );
    }

    #[tokio::test]
    async fn a_missing_resource_reads_as_none_and_reads_as_an_error_when_forced() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-missing-");
        let target = dir.path().join("state").join("never.json");
        assert_eq!(read_state(&target).await.ok().flatten(), None);
        let error = match read_state_file(&target).await {
            Ok(_) => panic!("a missing resource must refuse the file read"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), "State resource does not exist");
    }

    #[tokio::test]
    async fn listing_reports_only_direct_children() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-listing-");
        write_state_file(&dir.path().join("costs").join("a.json"), "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        write_state_file(
            &dir.path().join("costs").join("nested").join("b.json"),
            "{}",
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let listed = list_state_files(&dir.path().join("costs"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(listed, ["a.json"]);
    }

    #[tokio::test]
    async fn a_sqlite_root_routes_state_and_vectors_until_unbound() {
        let dir = crate::tests_support::temp_dir("nevermem-registry-sqlite-");
        let root = dir.path().join("data");
        let store = crate::sqlite::open_sqlite(&dir.path().join("db.sqlite3"))
            .unwrap_or_else(|e| panic!("{e}"));
        let probe = store.state();
        let token_path = dir.path().join("tokens.json");
        let binding = bind_state_store(
            &root,
            AnyStateStore::Sqlite(store.state()),
            Some(AnyVectorStore::Sqlite(store.vectors())),
            Some(&token_path),
        );
        write_state_file(&root.join("team").join("documents.json"), "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        write_state_file(&token_path, "tokens")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !root.exists(),
            "nothing lands on disk under a database root"
        );
        assert_eq!(
            probe.read("team/documents.json").await.ok().flatten(),
            Some("{}".to_owned())
        );
        assert_eq!(
            probe.read("state/tokens.json").await.ok().flatten(),
            Some("tokens".to_owned())
        );
        assert!(vector_store_at(&root).is_some());
        assert!(vector_store_at(&root.join("team")).is_some());
        assert!(vector_store_at(dir.path()).is_none());
        drop(binding);
        assert!(vector_store_at(&root).is_none());
    }

    #[test]
    fn a_database_class_failure_keeps_its_generic_message() {
        let wrapped = access_error(StateStoreKind::Postgres, StoreError::message("boom"));
        assert_eq!(wrapped.to_string(), "Database storage operation failed");
        assert!(wrapped.is_persistence());
        let already = access_error(
            StateStoreKind::Postgres,
            StoreError::Persistence(Box::new(StoreError::message("inner"))),
        );
        assert!(already.is_persistence());
        assert!(access_error(StateStoreKind::Sqlite, StoreError::message("boom")).is_persistence());
        let untouched = access_error(StateStoreKind::Filesystem, StoreError::message("boom"));
        assert_eq!(untouched.to_string(), "boom");
        assert!(!untouched.is_persistence());
    }
}
