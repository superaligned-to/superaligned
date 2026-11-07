//! The stored graph matches its oracle on every driver: the filesystem (which
//! keeps no graph rows, so only its views are checked), SQLite, and PostgreSQL
//! when `MEMORY_TEST_DATABASE_URL` is set.

use memory_store::filesystem::FsStorage;
use memory_store::postgres::{PostgresOptions, open_postgres_storage};
use memory_store::sqlite::{DEFAULT_FILE, open_sqlite};
use memory_tests::stored_graph::run;
use memory_tests::temp_dir;

const SEEDS: [u64; 4] = [1, 7, 42, 20_261_107];
const STEPS: usize = 120;

#[tokio::test]
async fn the_filesystem_views_match_the_records() {
    for seed in SEEDS {
        let dir = temp_dir("memory-stored-graph-fs-");
        run(&FsStorage::new(dir.path()), seed, STEPS).await;
    }
}

#[tokio::test]
async fn sqlite_keeps_its_graph_rows_in_step_with_the_records() {
    for seed in SEEDS {
        let dir = temp_dir("memory-stored-graph-sqlite-");
        let store = open_sqlite(&dir.path().join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
        run(&store.storage(), seed, STEPS).await;
    }
}

#[tokio::test]
async fn postgres_keeps_its_graph_rows_in_step_with_the_records() {
    let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    for seed in SEEDS {
        let schema = format!("test_graph_{seed}_{}", std::process::id());
        let store = open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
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
