//! The backend registry: resolves a state path to the store bound to it, and
//! carries the closed-set dispatch the ports cannot express as trait objects.
//!
//! The Node registry keeps module-level maps: roots bound to a backend at boot,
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

use crate::store::locator::{path_to_locator, resolve_path};
use crate::store::port::{LockFailed, StateStore, StateStoreKind, StoreError, TailRead};
use crate::store::postgres::PostgresStateStore;
pub use crate::store::postgres::detached;
use crate::store::vectors::AnyVectorStore;

/// The closed set of runtime state backends.
pub enum AnyStateStore {
    Postgres(PostgresStateStore),
}

impl AnyStateStore {
    #[must_use]
    pub fn kind(&self) -> StateStoreKind {
        match self {
            AnyStateStore::Postgres(store) => store.kind(),
        }
    }

    pub async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.read(key).await,
        }
    }

    pub async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.write(key, body).await,
        }
    }

    pub async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.append(key, body).await,
        }
    }

    pub async fn remove(&self, key: &str) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.remove(key).await,
        }
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.list(prefix).await,
        }
    }

    #[must_use]
    pub fn has_read_tail(&self) -> bool {
        match self {
            AnyStateStore::Postgres(store) => store.has_read_tail(),
        }
    }

    pub async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.read_tail(key, bytes).await,
        }
    }

    #[must_use]
    pub fn has_stream_seek(&self) -> bool {
        match self {
            AnyStateStore::Postgres(store) => store.has_stream_seek(),
        }
    }

    pub async fn stream_bounds(&self, key: &str) -> Result<Option<(i64, i64)>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_bounds(key).await,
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
        }
    }

    pub async fn stream_count(&self, key: &str) -> Result<u64, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_count(key).await,
        }
    }

    pub async fn stream_nth(&self, key: &str, n: u64) -> Result<Option<i64>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_nth(key, n).await,
        }
    }

    pub async fn stream_replace_many(
        &self,
        key: &str,
        entries: &[(i64, String)],
    ) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.stream_replace_many(key, entries).await,
        }
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.revision().await,
        }
    }

    pub async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.projection_revision().await,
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
        }
    }

    pub async fn close(&self) -> Result<(), StoreError> {
        match self {
            AnyStateStore::Postgres(store) => store.close().await,
        }
    }
}

/// Wraps a database-class failure the way `PersistenceError` does. An
/// unreachable database must stay distinguishable from a missing record.
#[must_use]
pub fn access_error(kind: StateStoreKind, error: StoreError) -> StoreError {
    match kind {
        StateStoreKind::Postgres if !error.is_persistence() => {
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

fn is_graph_subpath(root: &Path, resolved: &Path) -> bool {
    let Ok(rel) = resolved.strip_prefix(root) else {
        return false;
    };
    let mut comps = rel.components();
    matches!(
        (comps.next(), comps.next()),
        (
            Some(std::path::Component::Normal(first)),
            Some(std::path::Component::Normal(_))
        ) if first == "graphs"
    )
}

fn longest_prefix<'a, T>(
    entries: &'a [(PathBuf, Arc<T>)],
    resolved: &Path,
    allow_equal: bool,
) -> Option<(&'a Path, &'a Arc<T>)> {
    let mut best: Option<(&Path, &Arc<T>)> = None;
    for (root, item) in entries {
        if (!allow_equal && resolved == *root) || !resolved.starts_with(root) {
            continue;
        }
        if best.is_none_or(|(best_root, _)| root.as_os_str().len() > best_root.as_os_str().len()) {
            best = Some((root.as_path(), item));
        }
    }
    let (root, item) = best?;
    if is_graph_subpath(root, resolved) {
        return None;
    }
    Some((root, item))
}

/// The state store bound at the most specific root holding `path`.
///
/// # Errors
///
/// Fails when no store is bound at a root holding `path`.
pub fn state_store_at(path: &Path) -> Result<Arc<AnyStateStore>, StoreError> {
    let resolved = resolve_path(path);
    let registry = registry();
    longest_prefix(&registry.bindings, &resolved, true)
        .map(|(_, store)| Arc::clone(store))
        .ok_or_else(|| {
            StoreError::message(format!("no state store is bound for {}", path.display()))
        })
}

/// The vector store bound at the most specific root holding `path`; `None`
/// means the root has no vector store.
#[must_use]
pub fn vector_store_at(path: &Path) -> Option<Arc<AnyVectorStore>> {
    let resolved = resolve_path(path);
    let registry = registry();
    longest_prefix(&registry.vectors, &resolved, true).map(|(_, v)| Arc::clone(v))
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
    longest_prefix(&registry.bindings, &resolved, false)
        .map(|(root, store)| (Arc::clone(store), path_to_locator(root, &resolved)))
        .ok_or_else(|| {
            StoreError::message(format!("no state store is bound for {}", target.display()))
        })
}

pub async fn read_state(target: &Path) -> Result<Option<String>, StoreError> {
    let (store, key) = state_resource(target)?;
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

    fn bound(dir: &Path) -> crate::store::testing::TempDir {
        crate::store::testing::bound_at(dir.to_path_buf())
    }

    #[tokio::test]
    async fn an_unbound_path_is_refused() {
        let dir = crate::store::tests_support::temp_dir("memory-registry-unbound-");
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
        let dir = crate::store::tests_support::temp_dir("memory-registry-bound-");
        let store = bound(&dir.path().join("data"));
        let probe = store.store().state();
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
        drop(store);
        assert!(write_state_file(&target, "after").await.is_err());
    }

    #[tokio::test]
    async fn the_most_specific_bound_root_wins() {
        let dir = crate::store::tests_support::temp_dir("memory-registry-specific-");
        let _outer = bound(dir.path());
        let inner = bound(&dir.path().join("sub"));
        let target = dir.path().join("sub").join("state").join("x.json");
        write_state_file(&target, "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            inner
                .store()
                .state()
                .read("state/x.json")
                .await
                .ok()
                .flatten(),
            Some("{}".to_owned())
        );
    }

    #[tokio::test]
    async fn a_missing_resource_reads_as_none_and_reads_as_an_error_when_forced() {
        let dir = crate::store::tests_support::temp_dir("memory-registry-missing-");
        let _s = bound(dir.path());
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
        let dir = crate::store::tests_support::temp_dir("memory-registry-listing-");
        let _s = bound(dir.path());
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
    async fn a_bound_root_routes_state_and_vectors_until_unbound() {
        let dir = crate::store::tests_support::temp_dir("memory-registry-root-");
        let root = dir.path().join("data");
        let store = bound(&root);
        let probe = store.store().state();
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
        drop(store);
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
    }

    #[tokio::test]
    async fn dropped_graph_subpath_never_falls_back_to_parent_default_binding() {
        let dir = crate::store::tests_support::temp_dir("memory-registry-drop-fallback-");
        let root = dir.path().join("data");
        let default_store = bound(&root);
        let default_probe = default_store.store().state();
        let graph_dir = root.join("graphs").join("alpha");
        let graph_store = bound(&graph_dir);

        let target = graph_dir.join("recall-log.jsonl");
        write_state_file(&target, "{\"id\":\"m1\"}\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(vector_store_at(&graph_dir).is_some());
        assert!(state_store_at(&graph_dir).is_ok());

        // Drop the graph's binding while default stays bound at the parent root.
        drop(graph_store);

        assert!(
            state_store_at(&graph_dir).is_err(),
            "dropped graph root must not fall back to default"
        );
        assert!(
            state_store_at(&target).is_err(),
            "dropped graph subpath must not fall back to default"
        );
        assert!(
            state_resource(&target).is_err(),
            "dropped graph state resource must not fall back to default"
        );
        assert!(
            write_state_file(&graph_dir.join("leak.txt"), "leaked")
                .await
                .is_err(),
            "writing into dropped graph must error instead of touching default"
        );
        assert!(
            vector_store_at(&graph_dir).is_none(),
            "dropped graph vector root must not fall back to default"
        );
        assert_eq!(
            default_probe
                .read("graphs/alpha/leak.txt")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            None
        );
    }
}
