//! `bfm-store` — the storage seam and its backends.
//!
//! `StorageLike`/`StateStore`/`Cache` ports, locators,
//! rename-based atomic writes, and PostgreSQL schema v3.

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
pub mod schema;
pub mod testing;
pub mod upgrade;
pub mod vectors;

#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::{Path, PathBuf};

    pub(crate) use crate::store::testing::temp_dir as temp_store;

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

    pub(crate) async fn connect(
        url: &str,
    ) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
        let config: tokio_postgres::Config = url
            .parse()
            .unwrap_or_else(|err| panic!("test database URL: {err}"));
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });
        (client, driver)
    }

    pub(crate) async fn drop_schema(url: &str, schema: &str) {
        let (client, driver) = connect(url).await;
        client
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|err| panic!("{err:?}"));
        drop(client);
        let _ = driver.await;
    }

    pub(crate) async fn v6(
        url: &str,
        schema: &str,
    ) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
        use crate::store::schema::{
            CREATE_SCHEMA_VERSION_TABLE, INSERT_SCHEMA_VERSION, VERSION_1_STATEMENTS,
            VERSION_2_STATEMENTS, VERSION_3_STATEMENTS, VERSION_4_STATEMENTS, VERSION_5_STATEMENTS,
            VERSION_6_STATEMENTS,
        };
        let (client, driver) = connect(url).await;
        let run = |sql: String| {
            let client = &client;
            async move {
                client
                    .batch_execute(&sql)
                    .await
                    .unwrap_or_else(|err| panic!("{sql}: {err:?}"));
            }
        };
        run(format!(
            "create schema {schema}; set search_path to {schema}"
        ))
        .await;
        run(CREATE_SCHEMA_VERSION_TABLE.to_owned()).await;
        for statement in VERSION_1_STATEMENTS {
            run(statement.to_owned()).await;
        }
        client
            .execute(INSERT_SCHEMA_VERSION, &[&uuid::Uuid::new_v4().to_string()])
            .await
            .unwrap_or_else(|err| panic!("{err:?}"));
        for statement in VERSION_2_STATEMENTS
            .iter()
            .chain(&VERSION_3_STATEMENTS)
            .chain(&VERSION_4_STATEMENTS)
            .chain(&VERSION_5_STATEMENTS)
            .chain(&VERSION_6_STATEMENTS)
        {
            run((*statement).to_owned()).await;
        }
        (client, driver)
    }

    pub(crate) struct Taken;

    impl crate::store::upgrade::Backup for Taken {
        fn take<'a>(
            &'a self,
            _: &'a crate::store::upgrade::Old,
        ) -> crate::store::backup::BoxFut<'a, Result<String, crate::store::port::StoreError>>
        {
            Box::pin(async { Ok("nowhere".to_owned()) })
        }
    }

    pub(crate) async fn upgraded(url: &str, schema: &str) -> crate::store::postgres::PostgresStore {
        crate::store::postgres::open_postgres_storage_backed(
            crate::store::postgres::PostgresOptions {
                url: url.to_owned(),
                schema: Some(schema.to_owned()),
                cache: None,
                pool_max: None,
            },
            &Taken,
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"))
    }

    pub(crate) fn temp_dir(prefix: &str) -> TempDir {
        TempDir {
            path: crate::store::testing::fresh_dir(prefix),
        }
    }
}
