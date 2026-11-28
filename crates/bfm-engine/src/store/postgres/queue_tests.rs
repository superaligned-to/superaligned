use std::sync::Arc;

use super::state::PostgresStateStore;
use crate::store::ingest_queue_tests::{contract, depth_limit};
use crate::store::postgres::{PostgresOptions, open_postgres_storage};

async fn queue_case<F, Fut>(name: &str, run: F)
where
    F: FnOnce(Arc<PostgresStateStore>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL ingest queue test skipped: BFM_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_queue_{name}_{}", uuid::Uuid::new_v4().simple());
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    run(Arc::new(store.state())).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn the_ingest_queue_enqueues_deduplicates_and_reports_stats() {
    queue_case("contract", contract).await;
}

#[tokio::test]
async fn the_ingest_queue_refuses_a_full_queue() {
    queue_case("depth", depth_limit).await;
}

#[tokio::test]
#[ignore = "prints throughput numbers"]
async fn the_ingest_queue_throughput() {
    queue_case("bench", |q| {
        crate::store::ingest_queue_bench::run("postgres", q)
    })
    .await;
}
