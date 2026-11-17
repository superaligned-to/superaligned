//! `bfm-store` — the storage seam and its backends.
//!
//! `StorageLike`/`StorageFactory`/`StateStore`/`Cache` ports, locators,
//! rename-based atomic writes, and PostgreSQL schema v3.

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
pub mod old_namespaces;
pub mod port;
pub mod postgres;
pub mod postgres_vectors;
pub mod queue_any;
pub mod registry;
pub mod renames;
pub mod schema;
pub mod stats;
pub mod testing;
pub mod vectors;

#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::{Path, PathBuf};

    pub(crate) use crate::testing::temp_dir as temp_store;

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
        TempDir {
            path: crate::testing::fresh_dir(prefix),
        }
    }
}
