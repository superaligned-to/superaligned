//! `memory-store` — the storage seam and its backends.
//!
//! `StorageLike`/`StorageFactory`/`StateStore`/`Cache` ports, locators,
//! rename-based atomic writes, the filesystem tree, PostgreSQL schema v3, SQLite and
//! the Redis cache. Formats are frozen: a tree written by either engine reads
//! in the other.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod backup;
pub mod cache;
pub(crate) mod changes;
pub mod filesystem;
pub mod idempotency;
pub mod ledger;
pub mod locator;
pub mod pending;
pub mod port;
pub mod postgres;
pub mod postgres_vectors;
pub mod registry;
pub mod schema;
pub mod sqlite;
pub mod stats;
pub mod vectors;

/// Shared helpers for the crate's unit tests. Hand-rolled instead of taking a
/// `tempfile` dependency: the workspace lockfile ceiling is a written budget
/// and a temp-directory guard is thirty lines.
#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::{Path, PathBuf};

    pub(crate) struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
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
            Ok(()) => TempDir { path },
            Err(error) => panic!("could not create {}: {error}", path.display()),
        }
    }
}
