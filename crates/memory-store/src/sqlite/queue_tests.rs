use std::sync::Arc;

use rusqlite::Connection;

use super::*;
use crate::ingest_queue::{IngestQueueStore, Stats};
use crate::ingest_queue_tests::{concurrent_claims, contract, depth_limit};

fn open(dir: &Path) -> SqliteStore {
    open_sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"))
}

#[tokio::test]
async fn the_ingest_queue_claims_retries_and_fails_over_leases() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-queue-");
    contract(Arc::new(open(dir.path()).state())).await;
}

#[tokio::test]
async fn the_ingest_queue_refuses_a_full_queue() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-queue-depth-");
    depth_limit(Arc::new(open(dir.path()).state())).await;
}

#[tokio::test]
async fn concurrent_workers_never_claim_an_item_twice() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-queue-claims-");
    concurrent_claims(Arc::new(open(dir.path()).state())).await;
}

#[tokio::test]
async fn a_store_from_before_the_ingest_queue_gains_the_table_on_open() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-queue-upgrade-");
    let path = open(dir.path()).path().to_path_buf();
    let conn = Connection::open(&path).unwrap_or_else(|e| panic!("{e}"));
    conn.execute_batch("drop table ingest_queue; update schema_version set version = 3;")
        .unwrap_or_else(|e| panic!("{e}"));
    drop(conn);
    let st = open(dir.path())
        .state()
        .stats(None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(st, Stats::default());
}

#[tokio::test]
#[ignore = "prints throughput numbers"]
async fn the_ingest_queue_throughput() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-queue-bench-");
    crate::ingest_queue_bench::run("sqlite", Arc::new(open(dir.path()).state())).await;
}
