//! Temp directories with a PostgreSQL store bound at them, for tests that touch state paths.
//!
//! Each store lives in its own schema of the database `BFM_TEST_DATABASE_URL` names.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::postgres::{PostgresOptions, PostgresStorage, PostgresStore, open_postgres_storage};
use crate::postgres_vectors::ensure_vector_schema;
use crate::registry::{AnyStateStore, StateBinding, bind_state_store};
use crate::vectors::AnyVectorStore;

pub const URL_VAR: &str = "BFM_TEST_DATABASE_URL";

static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("test runtime: {e}"))
});

/// Runs `f` to completion on the helper runtime, from sync or async test code.
pub fn wait<T: Send>(f: impl Future<Output = T> + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| RT.block_on(f))
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

/// # Panics
///
/// When `BFM_TEST_DATABASE_URL` is unset: every store-backed test needs PostgreSQL.
#[must_use]
pub fn database_url() -> String {
    bfm_core::compat::env_var(URL_VAR).unwrap_or_else(|| {
        panic!("{URL_VAR} is unset: store-backed tests need a PostgreSQL database")
    })
}

struct Bound {
    store: PostgresStore,
    binding: StateBinding,
    schema: String,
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
        Self {
            store,
            binding,
            schema,
        }
    }

    fn close(self) {
        let Self {
            store,
            binding,
            schema,
        } = self;
        drop(binding);
        wait(async move {
            let _ = store.close().await;
            drop_schema(&database_url(), &schema).await;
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
        .batch_execute(&format!("drop schema if exists {schema} cascade"))
        .await;
    drop(client);
    let _ = driver.await;
}

async fn admin(sql: &str) -> Result<(), String> {
    let config = database_url()
        .parse::<tokio_postgres::Config>()
        .map_err(|e| e.to_string())?;
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|e| e.to_string())?;
    let driver = tokio::spawn(connection);
    let done = client.batch_execute(sql).await.map_err(|e| e.to_string());
    drop(client);
    let _ = driver.await;
    done
}

/// A database of its own, for a test that boots a whole server; dropped with the value.
pub struct Database {
    name: String,
    url: String,
}

impl Database {
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let sql = format!("drop database if exists {} with (force)", self.name);
        let _ = wait(async move { admin(&sql).await });
    }
}

/// # Panics
///
/// When the database cannot be created.
#[must_use]
pub fn fresh_database() -> Database {
    let name = format!("t_{}", uuid::Uuid::new_v4().simple());
    let sql = format!("create database {name}");
    wait(async move { admin(&sql).await }).unwrap_or_else(|e| panic!("{e}"));
    let base = database_url();
    let (head, query) = match base.split_once('?') {
        Some((head, query)) => (head, format!("?{query}")),
        None => (base.as_str(), String::new()),
    };
    let cut = head.rfind('/').unwrap_or(head.len());
    Database {
        url: format!("{}/{name}{query}", &head[..cut]),
        name,
    }
}

pub struct TempDir {
    path: PathBuf,
    bound: Option<Bound>,
    db: OnceLock<Database>,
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

    /// The URL of a database of this directory's own, created on first use.
    #[must_use]
    pub fn database_url(&self) -> String {
        self.db.get_or_init(fresh_database).url().to_owned()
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
        db: OnceLock::new(),
    }
}

/// Like `temp_dir`, for tests that only hold the path: the binding lives until the process exits.
#[must_use]
pub fn bound_dir(prefix: &str) -> PathBuf {
    let path = fresh_dir(prefix);
    drop(store_at(&path));
    path
}

/// Opens a store bound at `dir` until the process exits.
#[must_use]
pub fn store_at(dir: &Path) -> PostgresStorage {
    static HELD: Mutex<Vec<Bound>> = Mutex::new(Vec::new());
    let bound = Bound::open(dir);
    let storage = bound.store.storage();
    HELD.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(bound);
    storage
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
