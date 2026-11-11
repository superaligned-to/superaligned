//! The backend registry: resolves a state path to the store bound to it, and
//! carries the closed-set dispatch the ports cannot express as trait objects.
//!
//! Ported from `apps/server/src/persistence/registry.ts`. The
//! Node registry keeps module-level maps: roots bound to a backend at boot,
//! The port keeps the same shape and the same observable routing:
//!
//! - the most specific bound root wins;
//! - an unbound path is refused: state always lives in a bound database.
//!
//! `AnyStateStore` is the closed-set dispatch: the pinned toolchain cannot
//! build a `dyn StateStore` (its `with_lock<T>` is generic), so the backend
//! set is an enum and a new backend is a new arm. The PostgreSQL arm is one
//! such arm.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use crate::locator::{path_to_locator, resolve_path};
use crate::port::{LockFailed, StateStore, StateStoreKind, StoreError, TailRead};
use crate::postgres::PostgresStateStore;
pub use crate::postgres::detached;
use crate::sqlite::SqliteStateStore;
use crate::vectors::AnyVectorStore;

/// The closed set of runtime state backends.
pub enum AnyStateStore {
    Postgres(PostgresStateStore),
    Sqlite(SqliteStateStore),
}

impl AnyStateStore {
    #[must_use]
    pub fn kind(&self) -> StateStoreKind {
        match self {
            AnyStateStore::Postgres(store) => store.kind(),
            AnyStateStore::Sqlite(store) => store.kind(),
        }
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.read(key).await,
            AnyStateStore::Sqlite(store) => store.read(key).await,
        }
    }

    pub async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.write(key, body).await,
            AnyStateStore::Sqlite(store) => store.write(key, body).await,
        }
    }

    pub async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.append(key, body).await,
            AnyStateStore::Sqlite(store) => store.append(key, body).await,
        }
    }

    pub async fn remove(&self, key: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.remove(key).await,
            AnyStateStore::Sqlite(store) => store.remove(key).await,
        }
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.list(prefix).await,
            AnyStateStore::Sqlite(store) => store.list(prefix).await,
        }
    }

    #[must_use]
    pub fn has_read_tail(&self) -> bool {
        match self {
            AnyStateStore::Postgres(store) => store.has_read_tail(),
            AnyStateStore::Sqlite(store) => store.has_read_tail(),
        }
    }

    pub async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.read_tail(key, bytes).await,
            AnyStateStore::Sqlite(store) => store.read_tail(key, bytes).await,
        }
    }

    #[must_use]
    pub fn has_stream_seek(&self) -> bool {
        match self {
            AnyStateStore::Postgres(store) => store.has_stream_seek(),
            AnyStateStore::Sqlite(store) => store.has_stream_seek(),
        }
    }

    pub async fn stream_bounds(&self, key: &str) -> Result<Option<(i64, i64)>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_bounds(key).await,
            AnyStateStore::Sqlite(store) => store.stream_bounds(key).await,
        }
    }

    pub async fn stream_seek(
        &self,
        key: &str,
        from: i64,
        limit: usize,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_seek(key, from, limit).await,
            AnyStateStore::Sqlite(store) => store.stream_seek(key, from, limit).await,
        }
    }

    pub async fn stream_count(&self, key: &str) -> Result<u64, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_count(key).await,
            AnyStateStore::Sqlite(store) => store.stream_count(key).await,
        }
    }

    pub async fn stream_nth(&self, key: &str, n: u64) -> Result<Option<i64>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_nth(key, n).await,
            AnyStateStore::Sqlite(store) => store.stream_nth(key, n).await,
        }
    }

    pub async fn stream_replace_many(
        &self,
        key: &str,
        entries: &[(i64, String)],
    ) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_replace_many(key, entries).await,
            AnyStateStore::Sqlite(store) => store.stream_replace_many(key, entries).await,
        }
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.revision().await,
            AnyStateStore::Sqlite(store) => store.revision().await,
        }
    }

    pub async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.projection_revision().await,
            AnyStateStore::Sqlite(store) => store.projection_revision().await,
        }
    }

    pub async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send + LockFailed,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        match self {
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
            AnyStateStore::Postgres(store) => store.close().await,
            AnyStateStore::Sqlite(store) => store.close().await,
        }
    }
}

/// Wraps a database-class failure the way `PersistenceError` does. An
/// unreachable database must stay distinguishable from a missing record.
#[must_use]
pub fn access_error(kind: StateStoreKind, error: StoreError) -> StoreError {
    match kind {
        StateStoreKind::Postgres | StateStoreKind::Sqlite if !error.is_persistence() => {
            StoreError::Persistence(Box::new(error))
        }
        _ => error,
    }
}

struct Registry {
    bindings: Vec<(PathBuf, Arc<AnyStateStore>)>,
    vectors: Vec<(PathBuf, Arc<AnyVectorStore>)>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        bindings: Vec::new(),
        vectors: Vec::new(),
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
        if let Some(vectors) = &self.vectors {
            registry
                .vectors
                .retain(|(root, v)| !(root == &self.root && Arc::ptr_eq(v, vectors)));
        }
    }
}

/// Binds resource locators under `root` to a backend, and the root's vector store
/// when the backend keeps vectors in the database; no directories are
/// created here.
pub fn bind_state_store(
    root: &Path,
    store: AnyStateStore,
    vectors: Option<AnyVectorStore>,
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
    registry
        .vectors
        .retain(|(existing, _)| existing != &resolved);
    let vectors = vectors.map(Arc::new);
    if let Some(v) = &vectors {
        registry.vectors.push((resolved.clone(), Arc::clone(v)));
    }
    StateBinding {
        root: resolved,
        store,
        vectors,
    }
}

/// The vector store bound at the most specific root holding `path`; `None`
/// means the root has no vector store.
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
///
/// # Errors
///
/// Fails when no store is bound at a root holding `target`.
pub fn state_resource(target: &Path) -> Result<(Arc<AnyStateStore>, String), StoreError> {
    let resolved = resolve_path(target);
    let registry = registry();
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
    match best {
        Some((root, store)) => Ok((store, path_to_locator(&root, &resolved))),
        None => Err(StoreError::message(format!(
            "no state store is bound for {}",
            target.display()
        ))),
    }
}

pub async fn read_state(target: &Path) -> Result<Option<String>, StoreError> {
    let (store, key) = state_resource(target)?;
    let read = store
        .read(&key)
        .await
        .map_err(|error| access_error(store.kind(), error))?;
    if read.is_some() {
        return Ok(read);
    }
    for earlier in crate::renames::earlier_keys(&key) {
        let found = store
            .read(&earlier)
            .await
            .map_err(|error| access_error(store.kind(), error))?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// `readStateFile`: a missing resource is an error here, unlike `read_state`.
pub async fn read_state_file(target: &Path) -> Result<String, StoreError> {
    match read_state(target).await? {
        Some(body) => Ok(body),
        None => Err(StoreError::state_missing()),
    }
}

pub async fn write_state_file(target: &Path, body: &str) -> Result<(), StoreError> {
    let (store, key) = state_resource(target)?;
    store
        .write(&key, body)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

pub async fn append_state_file(target: &Path, body: &str) -> Result<(), StoreError> {
    let (store, key) = state_resource(target)?;
    store
        .append(&key, body)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

pub async fn remove_state_file(target: &Path) -> Result<(), StoreError> {
    let (store, key) = state_resource(target)?;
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
    T: Send + LockFailed,
{
    match state_resource(target) {
        Ok((store, key)) => store.with_lock(&key, work).await,
        Err(err) => T::lock_failed(err),
    }
}

pub async fn with_state_lock_result<T, F, Fut>(target: &Path, work: F) -> Result<T, StoreError>
where
    T: Send,
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = Result<T, StoreError>> + Send,
{
    let (store, key) = state_resource(target)?;
    store
        .with_lock_result(&key, work)
        .await
        .map_err(|error| access_error(store.kind(), error))
}

/// Direct children of a directory, as resource keys relative to it.
pub async fn list_state_files(directory: &Path) -> Result<Vec<String>, StoreError> {
    let (store, key) = state_resource(&directory.join("__listing__"))?;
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

    fn bound(dir: &Path, file: &str) -> (crate::sqlite::SqliteStore, StateBinding) {
        let store = crate::sqlite::open_sqlite(&dir.join(file)).unwrap_or_else(|e| panic!("{e}"));
        let binding = store.bind(dir);
        (store, binding)
    }

    #[tokio::test]
    async fn an_unbound_path_is_refused() {
        let dir = crate::tests_support::temp_dir("memory-registry-unbound-");
        let target = dir.path().join("state").join("settings.toml");
        let err = write_state_file(&target, "{}")
            .await
            .err()
            .unwrap_or_else(|| panic!("an unbound write must fail"));
        assert!(err.to_string().contains("no state store is bound"), "{err}");
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn a_bound_root_routes_reads_and_writes_through_its_store() {
        let dir = crate::tests_support::temp_dir("memory-registry-bound-");
        let (store, binding) = bound(&dir.path().join("data"), "db.sqlite3");
        let probe = store.state();
        let target = dir.path().join("data").join("state").join("sample.json");
        write_state_file(&target, "bound")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            read_state(&target).await.unwrap_or_else(|e| panic!("{e}")),
            Some("bound".to_owned())
        );
        assert_eq!(
            probe.read("state/sample.json").await.ok().flatten(),
            Some("bound".to_owned())
        );
        assert!(!target.exists());
        drop(binding);
        assert!(write_state_file(&target, "after").await.is_err());
    }

    #[tokio::test]
    async fn the_most_specific_bound_root_wins() {
        let dir = crate::tests_support::temp_dir("memory-registry-specific-");
        let (_outer, _ob) = bound(dir.path(), "outer.sqlite3");
        let (inner, _ib) = bound(&dir.path().join("sub"), "inner.sqlite3");
        let target = dir.path().join("sub").join("state").join("x.json");
        write_state_file(&target, "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            inner.state().read("state/x.json").await.ok().flatten(),
            Some("{}".to_owned())
        );
    }

    #[tokio::test]
    async fn a_missing_resource_reads_as_none_and_reads_as_an_error_when_forced() {
        let dir = crate::tests_support::temp_dir("memory-registry-missing-");
        let (_s, _b) = bound(dir.path(), "db.sqlite3");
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
        let dir = crate::tests_support::temp_dir("memory-registry-listing-");
        let (_s, _b) = bound(dir.path(), "db.sqlite3");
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
        let dir = crate::tests_support::temp_dir("memory-registry-sqlite-");
        let root = dir.path().join("data");
        let store = crate::sqlite::open_sqlite(&dir.path().join("db.sqlite3"))
            .unwrap_or_else(|e| panic!("{e}"));
        let probe = store.state();
        let binding = bind_state_store(
            &root,
            AnyStateStore::Sqlite(store.state()),
            Some(AnyVectorStore::Sqlite(store.vectors())),
        );
        write_state_file(&root.join("team").join("documents.json"), "{}")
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
    }
}
