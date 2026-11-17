//! `bfm-store` — the storage seam and its backends.
//!
//! `StorageLike`/`StorageFactory`/`StateStore`/`Cache` ports, locators,
//! rename-based atomic writes, PostgreSQL schema v3 and SQLite.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod backup;
pub mod cache;
pub(crate) mod changes;
pub mod chunking;
pub mod idempotency;
pub mod ingest_queue;
#[cfg(test)]
mod ingest_queue_bench;
#[cfg(test)]
mod ingest_queue_tests;
pub mod ledger;
pub mod locator;
mod lock;
pub mod old_namespaces;
pub mod port;
pub mod postgres;
pub mod postgres_vectors;
pub mod queue_any;
pub mod registry;
pub mod renames;
pub mod schema;
pub mod sqlite;
pub mod stats;
pub mod testing;
pub mod vectors;

/// Shared helpers for the crate's unit tests. Hand-rolled instead of taking a
/// `tempfile` dependency: the workspace lockfile ceiling is a written budget
/// and a temp-directory guard is thirty lines.
#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::{Path, PathBuf};

    pub(crate) struct TempDir {
        path: PathBuf,
        _bound: Option<(crate::sqlite::SqliteStore, crate::registry::StateBinding)>,
    }

    impl TempDir {
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            self._bound = None;
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    pub(crate) fn temp_store(prefix: &str) -> TempDir {
        let mut dir = temp_dir(prefix);
        let store = crate::sqlite::open_sqlite(&dir.path.join(crate::sqlite::DEFAULT_FILE))
            .unwrap_or_else(|err| panic!("{err}"));
        let binding = store.bind(&dir.path);
        dir._bound = Some((store, binding));
        dir
    }

    /// Drops a test schema over its own connection, after the store that owns
    /// it has closed: the store's background index build would otherwise race
    /// the drop and fail it with "tuple concurrently updated".
    pub(crate) async fn drop_schema(url: &str, schema: &str) {
        let config: tokio_postgres::Config = url
            .parse()
            .unwrap_or_else(|err| panic!("test database URL: {err}"));
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let driver = tokio::spawn(connection);

        client
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|err| panic!("{err:?}"));

        drop(client);
        let _ = driver.await;
    }

    pub(crate) fn temp_dir(prefix: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir { path, _bound: None },
            Err(error) => panic!("could not create {}: {error}", path.display()),
        }
    }
}
