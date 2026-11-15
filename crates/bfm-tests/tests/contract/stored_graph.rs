//! The stored graph matches its oracle on every driver: SQLite, and PostgreSQL
//! when `BFM_TEST_DATABASE_URL` is set.

use bfm_store::postgres::{PostgresOptions, open_postgres_storage};
use bfm_store::sqlite::{DEFAULT_FILE, open_sqlite};
use bfm_tests::stored_graph::run;
use bfm_tests::temp_dir;

const SEEDS: [u64; 4] = [1, 7, 42, 20_261_107];
const STEPS: usize = 120;

#[tokio::test]
async fn sqlite_keeps_its_graph_rows_in_step_with_the_records() {
    for seed in SEEDS {
        let dir = temp_dir("bfm-stored-graph-sqlite-");
        let store = open_sqlite(&dir.path().join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
        run(&store.storage(), seed, STEPS).await;
    }
}

#[tokio::test]
async fn postgres_keeps_its_graph_rows_in_step_with_the_records() {
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    for seed in SEEDS {
        let schema = format!("test_graph_{seed}_{}", std::process::id());
        let store = open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
            pool_max: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        run(&store.storage(), seed, STEPS).await;
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let task = tokio::spawn(conn);
        client
            .execute(&format!("drop schema {schema} cascade"), &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        drop(client);
        let _ = task.await;
    }
}
