//! Temp directories with a PostgreSQL store bound at them, for tests that touch state paths.
//!
//! Each store lives in its own schema of the database `BFM_TEST_DATABASE_URL` names.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use crate::core::namespaces::NAMESPACE;
use crate::core::types::{MemoryFrontmatter, MemoryWrite};

use crate::store::port::StorageLike as _;
use crate::store::postgres::{
    PostgresOptions, PostgresStorage, PostgresStore, open_postgres_storage,
};
use crate::store::postgres_vectors::ensure_vector_schema;
use crate::store::registry::{AnyStateStore, StateBinding, bind_state_store};
use crate::store::vectors::AnyVectorStore;

pub const URL_VAR: &str = "BFM_TEST_DATABASE_URL";

static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("test runtime: {e}"))
});

const OPEN_LIMIT: Duration = Duration::from_secs(120);
const CLOSE_LIMIT: Duration = Duration::from_secs(20);

/// Runs `f` to completion on the helper runtime, from sync or async test code.
///
/// # Panics
///
/// When `f` takes longer than two minutes: a hang must fail, not wait.
pub fn wait<T: Send>(f: impl Future<Output = T> + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| RT.block_on(async { tokio::time::timeout(OPEN_LIMIT, f).await }))
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
    .unwrap_or_else(|_| {
        panic!("a test store did not open in {OPEN_LIMIT:?}: look for a blocked session in pg_stat_activity")
    })
}

/// # Panics
///
/// When `BFM_TEST_DATABASE_URL` is unset: every store-backed test needs PostgreSQL.
#[must_use]
pub fn database_url() -> String {
    crate::core::compat::env_var(URL_VAR).unwrap_or_else(|| {
        panic!("{URL_VAR} is unset: store-backed tests need a PostgreSQL database")
    })
}

type Held = HashMap<PathBuf, (String, PostgresStorage)>;

static SCHEMAS: Mutex<Option<Held>> = Mutex::new(None);

fn schemas<T>(f: impl FnOnce(&mut Held) -> T) -> T {
    let mut held = SCHEMAS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(held.get_or_insert_with(HashMap::new))
}

/// The URL that opens the store bound at `dir`, for a test that boots a server on it.
///
/// # Panics
///
/// When no test store is bound at `dir`.
#[must_use]
pub fn url_at(dir: &Path) -> String {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    match schemas(|m| m.get(&dir).map(|(schema, _)| schema.clone())) {
        Some(schema) => url_in(&schema),
        None => panic!("no test store is bound at {}", dir.display()),
    }
}

struct Bound {
    store: PostgresStore,
    binding: StateBinding,
    schema: String,
    path: PathBuf,
}

impl Bound {
    fn open(path: &Path) -> Self {
        let url = database_url();
        let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
        let named = schema.clone();
        let (store, vectors) = wait(async move {
            let store = open_postgres_storage(PostgresOptions {
                url,
                schema: Some(named),
                cache: None,
                pool_max: None,
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
            let vectors = ensure_vector_schema(&store)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            (store, vectors)
        });
        let binding = bind_state_store(
            path,
            AnyStateStore::Postgres(store.state()),
            Some(AnyVectorStore::Postgres(vectors)),
        );
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        schemas(|m| m.insert(path.clone(), (schema.clone(), store.storage())));
        Self {
            store,
            binding,
            schema,
            path,
        }
    }

    fn close(self) {
        let Self {
            store,
            binding,
            schema,
            path,
        } = self;
        schemas(|m| m.remove(&path));
        drop(binding);
        let url = database_url();
        RT.spawn(async move {
            let _ = tokio::time::timeout(CLOSE_LIMIT, store.close()).await;
            if tokio::time::timeout(CLOSE_LIMIT, drop_schema(&url, &schema))
                .await
                .is_err()
            {
                crate::core::log::warn(
                    "store",
                    "a test schema was left behind: dropping it timed out",
                    &[("schema", serde_json::Value::String(schema))],
                );
            }
        });
    }
}

/// Drops a test schema over its own connection, after the store that owns it has closed.
pub async fn drop_schema(url: &str, schema: &str) {
    let Ok(config) = url.parse::<tokio_postgres::Config>() else {
        return;
    };
    let Ok((client, connection)) = config.connect(tokio_postgres::NoTls).await else {
        return;
    };
    let driver = tokio::spawn(connection);
    let _ = client
        .batch_execute(&format!(
            "set lock_timeout = '10s'; drop schema if exists {schema} cascade"
        ))
        .await;
    drop(client);
    let _ = driver.await;
}

/// `BFM_TEST_DATABASE_URL` with `schema` as its `schema` parameter.
#[must_use]
pub fn url_in(schema: &str) -> String {
    let base = database_url();
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}schema={schema}")
}

/// A database URL naming a schema no store has opened yet.
#[must_use]
pub fn fresh_url() -> String {
    url_in(&format!("t_{}", uuid::Uuid::new_v4().simple()))
}

pub struct TempDir {
    path: PathBuf,
    bound: Option<Bound>,
}

impl TempDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn bound(&self) -> &Bound {
        match &self.bound {
            Some(bound) => bound,
            None => panic!("{} has no store", self.path.display()),
        }
    }

    #[must_use]
    pub fn storage(&self) -> PostgresStorage {
        self.bound().store.storage()
    }

    #[must_use]
    pub fn store(&self) -> &PostgresStore {
        &self.bound().store
    }

    #[must_use]
    pub fn schema(&self) -> &str {
        &self.bound().schema
    }

    /// The URL that opens this directory's store, for a test that boots a server on it.
    #[must_use]
    pub fn database_url(&self) -> String {
        url_in(self.schema())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(bound) = self.bound.take() {
            bound.close();
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A temp directory with a store bound at it, so state paths under it resolve.
#[must_use]
pub fn temp_dir(prefix: &str) -> TempDir {
    bound_at(fresh_dir(prefix))
}

/// A store bound at `path`; dropping it removes the directory and the store.
#[must_use]
pub fn bound_at(path: PathBuf) -> TempDir {
    let bound = Bound::open(&path);
    TempDir {
        path,
        bound: Some(bound),
    }
}

/// Like `temp_dir`, for tests that only hold the path: the binding lives until the process exits.
#[must_use]
pub fn bound_dir(prefix: &str) -> PathBuf {
    let path = fresh_dir(prefix);
    drop(store_at(&path));
    path
}

/// The store bound at `dir`; when none is, opens one that stays bound until the process exits.
#[must_use]
pub fn store_at(dir: &Path) -> PostgresStorage {
    static HELD: Mutex<Vec<Bound>> = Mutex::new(Vec::new());
    let at = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Some(storage) = schemas(|m| m.get(&at).map(|(_, storage)| storage.clone())) {
        return storage;
    }
    let bound = Bound::open(dir);
    let storage = bound.store.storage();
    HELD.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(bound);
    storage
}

/// Writes one record per id, for a test that hangs vectors on existing nodes.
///
/// # Panics
///
/// When a write is refused.
pub async fn seed_nodes(storage: &PostgresStorage, ids: &[&str]) {
    let at = "2026-03-01T00:00:00.000Z";
    for id in ids {
        storage
            .write_memory(MemoryWrite {
                frontmatter: MemoryFrontmatter::new(*id, "fact", at, at, "test", NAMESPACE),
                content: format!("node {id}"),
            })
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
}

/// A fresh directory with no store bound at it.
#[must_use]
pub fn fresh_dir(prefix: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::create_dir_all(&path) {
        panic!("failed to create {}: {error}", path.display());
    }
    std::fs::canonicalize(&path).unwrap_or(path)
}

#[must_use]
pub fn alias_node(
    ns: &str,
    entry: &crate::core::entity_alias::AliasEntry,
) -> crate::core::graph::types::Node {
    let mut properties = match serde_json::to_value(entry) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    properties.insert("namespace".to_owned(), ns.into());
    crate::core::graph::types::Node {
        kind: crate::store::postgres::ALIAS.to_owned(),
        properties,
        ..Default::default()
    }
}
