//! The SQLite backend: one file holding memories, state documents, append
//! streams, vectors and the stored graph, in the PostgreSQL v4 shapes.
//!
//! One `rusqlite::Connection` per open store behind a mutex, every call on the
//! blocking pool. Each mutation is one `BEGIN IMMEDIATE` transaction that also
//! bumps the revision row. `with_lock` is an in-process per-key lock: across
//! processes SQLite's own file locking is all there is, which is weaker than
//! PostgreSQL's advisory locks.
//!
//! State bodies may be SQLite BLOBs (state writes) or TEXT (stats writes and
//! existing rows). Reads join their raw bytes before UTF-8 decoding; tail
//! windows count bytes for both representations. Numeric and NULL bodies are
//! not serialized state and remain type errors.

mod chunk;
#[cfg(test)]
mod chunk_tests;
mod graph;
mod queue;
#[cfg(test)]
mod queue_tests;
mod schema;
mod state;
mod storage;
mod vectors;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::port::{StorageFactory, StoreError};

pub use state::SqliteStateStore;
pub use storage::SqliteStorage;
pub use vectors::SqliteVectors;

/// The file a `sqlite` store uses when `database_url` names none.
pub const DEFAULT_FILE: &str = "memory.sqlite3";

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        StoreError::message(err.to_string())
    }
}

pub(crate) struct Db {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
    identity: String,
    changes: crate::changes::ChangeLog,
}

#[derive(Clone, Default)]
pub(crate) struct Bump {
    pub(crate) projection: bool,
    pub(crate) vectors: bool,
    pub(crate) changed: Option<String>,
}

impl Bump {
    pub(crate) fn of(self, id: &str) -> Self {
        Self {
            changed: Some(id.to_owned()),
            ..self
        }
    }
}

impl Db {
    pub(crate) async fn call<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = match conn.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            f(&mut guard)
        })
        .await
        .map_err(|err| StoreError::message(format!("SQLite worker failed: {err}")))?
    }

    pub(crate) async fn with_memory_lock<T, F, Fut>(&self, work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = T> + Send,
    {
        crate::lock::with_key_lock(&format!("sqlite:memories:{}", self.identity), work).await
    }

    /// Runs `f` in one immediate transaction; `f` answers the revision bump
    /// the commit carries, so a no-op mutation leaves the revision alone.
    pub(crate) async fn mutate<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<(T, Option<Bump>), StoreError> + Send + 'static,
    {
        let (val, moved) = self
            .with_memory_lock(|| {
                self.call(move |conn| {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let (val, bump) = f(&tx)?;
                    let mut moved = None;
                    if let Some(b) = bump {
                        let rev: i64 = tx.query_row(
                            "update schema_version set revision = revision + 1, \
                         projection_revision = projection_revision + ?1, \
                         vector_revision = vector_revision + ?2 where singleton = 1 \
                         returning projection_revision",
                            (i64::from(b.projection), i64::from(b.vectors)),
                            |r| r.get(0),
                        )?;
                        if b.projection {
                            moved = Some((rev, b.changed.into_iter().collect()));
                        }
                    }
                    tx.commit()?;
                    Ok((val, moved))
                })
            })
            .await?;
        if let Some((rev, ids)) = moved {
            self.changes.record(rev, ids);
        }
        Ok(val)
    }

    pub(crate) async fn counter(&self, column: &'static str) -> Result<String, StoreError> {
        let identity = self.identity.clone();
        self.call(move |conn| {
            let n: i64 = conn.query_row(
                &format!("select {column} from schema_version where singleton = 1"),
                [],
                |row| row.get(0),
            )?;
            Ok(format!("{identity}:{n}"))
        })
        .await
    }
}

/// An open SQLite file: the memory storage, the state store and the vectors
/// share one connection.
pub struct SqliteStore {
    db: Arc<Db>,
}

impl SqliteStore {
    #[must_use]
    pub fn storage(&self) -> SqliteStorage {
        SqliteStorage::new(Arc::clone(&self.db))
    }

    #[must_use]
    pub fn state(&self) -> SqliteStateStore {
        SqliteStateStore::new(Arc::clone(&self.db))
    }

    #[must_use]
    pub fn vectors(&self) -> SqliteVectors {
        SqliteVectors::new(Arc::clone(&self.db))
    }

    /// Binds the store's state and vectors to the resource paths under `root`.
    #[must_use]
    pub fn bind(&self, root: &Path) -> crate::registry::StateBinding {
        crate::registry::bind_state_store(
            root,
            crate::registry::AnyStateStore::Sqlite(self.state()),
            Some(crate::vectors::AnyVectorStore::Sqlite(self.vectors())),
        )
    }

    pub async fn only_default(&self) -> Result<(), StoreError> {
        let found = self
            .db
            .call(|conn| {
                let mut st = conn.prepare(crate::old_namespaces::FOUND)?;
                let rows = st.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<Result<Vec<String>, _>>()?)
            })
            .await?;
        crate::old_namespaces::only_default(&found, None)
    }

    #[must_use]
    pub fn identity(&self) -> &str {
        &self.db.identity
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.db.path
    }
}

/// Opens (creating when absent, mode 0600) and migrates the file at `path`.
pub fn open_sqlite(path: &Path) -> Result<SqliteStore, StoreError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    create_private(path)?;
    let mut conn = Connection::open(path)?;
    let identity = schema::prepare(&mut conn)?;
    Ok(SqliteStore {
        db: Arc::new(Db {
            conn: Arc::new(Mutex::new(conn)),
            path: path.to_path_buf(),
            identity,
            changes: crate::changes::ChangeLog::default(),
        }),
    })
}

// The file holds tokens (the token store aliases into it), and SQLite gives
// its -wal/-shm files the main file's mode.
fn create_private(path: &Path) -> Result<(), StoreError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts.open(path)?;
    Ok(())
}

/// `sqlite:///abs/path`, `sqlite:/abs/path` or `sqlite:rel/path`, with
/// percent escapes decoded.
pub fn sqlite_path_of(url: &str) -> Result<PathBuf, StoreError> {
    let rest = url
        .strip_prefix("sqlite:")
        .ok_or_else(|| StoreError::message("database_url must use sqlite protocol"))?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    if rest.is_empty() {
        return Err(StoreError::message("database_url names no SQLite file"));
    }
    Ok(PathBuf::from(
        crate::postgres::decode_uri_component(rest)
            .map_err(|_| StoreError::message("database_url is not a valid sqlite URL"))?,
    ))
}

/// The file a `sqlite` config names: its `database_url`, else
/// `<data_dir>/memory.sqlite3`.
pub fn sqlite_file(url: Option<&str>, data_dir: &Path) -> Result<PathBuf, StoreError> {
    url.map_or_else(|| Ok(data_dir.join(DEFAULT_FILE)), sqlite_path_of)
}

/// The conformance lanes' factory: a store over `<base_dir>/memory.sqlite3`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SqliteStorageFactory;

impl StorageFactory for SqliteStorageFactory {
    type Storage = SqliteStorage;

    fn create(&self, base_dir: &Path) -> SqliteStorage {
        match open_sqlite(&base_dir.join(DEFAULT_FILE)) {
            Ok(store) => store.storage(),
            Err(err) => panic!(
                "could not open the SQLite store under {}: {err}",
                base_dir.display()
            ),
        }
    }

    fn clear_all_static_caches(&self) {}
}

#[cfg(test)]
mod tests;
