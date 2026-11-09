//! The PostgreSQL vector lane: the shared vector scenario against
//! `PgVectors`, plus what is PostgreSQL's own (the mode choice, the ladder
//! staying at v3, revision bumps). Env-gated like `contract_pg_round_trip`;
//! `MEMORY_TEST_PG_VECTOR_MODE=native|portable` makes CI assert which image
//! it ran against.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_store::port::{StateStore, StoreError};
use memory_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage};
use memory_store::postgres_vectors::{VectorMode, ensure_vector_schema};
use memory_store::vectors::{AnyVectorStore, SpaceHeader, VectorRow};
use memory_tests::conformance::{self, ok};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

fn schema() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("test_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst))
}

async fn admin(url: &str) -> Client {
    let mut cfg: Config = url.parse().unwrap_or_else(|err| panic!("{err}"));
    cfg.ssl_mode(SslMode::Disable);
    let (client, conn) = cfg
        .connect(NoTls)
        .await
        .unwrap_or_else(|err| panic!("admin connection: {err}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn open(url: &str, schema: &str) -> PostgresStore {
    ok(
        open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: Some(schema.to_owned()),
            cache: None,
        })
        .await,
        "open",
    )
}

fn expected_mode() -> Option<VectorMode> {
    match std::env::var("MEMORY_TEST_PG_VECTOR_MODE").ok()?.as_str() {
        "native" => Some(VectorMode::Native),
        "portable" => Some(VectorMode::Portable),
        other => panic!("MEMORY_TEST_PG_VECTOR_MODE={other}"),
    }
}

#[tokio::test]
async fn vectors_conform_in_the_mode_the_database_allows() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL vector lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    eprintln!("mode={}", vecs.mode().as_str());
    if let Some(want) = expected_mode() {
        assert_eq!(vecs.mode(), want);
    }
    let state = store.state();
    let rev = ok(state.revision().await, "revision");
    let proj = ok(state.projection_revision().await, "projection");
    conformance::vectors_upsert_search_and_forget_by_space(&AnyVectorStore::Postgres(vecs)).await;
    assert_ne!(ok(state.revision().await, "revision"), rev);
    assert_eq!(ok(state.projection_revision().await, "projection"), proj);
    let _ = store.close().await;
    let _ = admin(&url)
        .await
        .execute(&format!("drop schema if exists {s} cascade"), &[])
        .await;
}

#[tokio::test]
async fn the_ladder_stays_at_the_core_version_and_the_mode_is_chosen_once() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL vector lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let first = ok(ensure_vector_schema(&store).await, "ensure").mode();
    let again = ok(ensure_vector_schema(&store).await, "ensure again").mode();
    assert_eq!(first, again);
    let a = admin(&url).await;
    let version: i32 = a
        .query_one(&format!("select version from {s}.schema_version"), &[])
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .get(0);
    assert_eq!(
        version,
        memory_store::schema::CURRENT_VERSION,
        "vectors must not move the core ladder"
    );
    let _ = store.close().await;
    let _ = a
        .execute(&format!("drop schema if exists {s} cascade"), &[])
        .await;
}

#[tokio::test]
async fn a_portable_table_stays_portable_when_pgvector_appears() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL vector lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let a = admin(&url).await;
    a.batch_execute(&format!(
        "create table {s}.vector_schema_version (singleton boolean primary key default true check (singleton), \
         version integer not null, mode text not null, revision bigint not null default 0); \
         insert into {s}.vector_schema_version(version, mode) values (1, 'portable'); \
         create table {s}.vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
         create table {s}.vectors (namespace text not null, space_id text not null references {s}.vector_spaces, \
         hash text not null, memory_id text not null, embedding real[] not null, primary key (namespace, space_id, hash))"
    ))
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    assert_eq!(vecs.mode(), VectorMode::Portable);
    conformance::vectors_upsert_search_and_forget_by_space(&AnyVectorStore::Postgres(vecs)).await;
    let _ = store.close().await;
    let _ = a
        .execute(&format!("drop schema if exists {s} cascade"), &[])
        .await;
}

fn header(id: &str) -> SpaceHeader {
    SpaceHeader {
        id: id.to_owned(),
        model: "m".to_owned(),
        dimensions: 2,
        revision: None,
    }
}

fn vector(ns: &str, hash: &str) -> VectorRow {
    VectorRow {
        namespace: ns.to_owned(),
        space_id: "m@2".to_owned(),
        hash: hash.to_owned(),
        memory_id: hash.to_owned(),
        v: vec![1.0, 0.0],
    }
}

#[tokio::test]
async fn the_vector_revision_row_is_locked_only_for_the_commit() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL vector lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = Arc::new(AnyVectorStore::Postgres(ok(
        ensure_vector_schema(&store).await,
        "ensure",
    )));
    let a = admin(&url).await;
    let rev = || async {
        a.query_one(
            &format!("select revision from {s}.vector_schema_version"),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .get::<_, i64>(0)
    };
    let r0 = rev().await;
    let probe = admin(&url).await;
    let lock_sql = format!("select revision from {s}.vector_schema_version for update nowait");
    let free = ok(
        store
            .state()
            .with_lock_result("vectors-test", || {
                let vecs = Arc::clone(&vecs);
                async move {
                    vecs.upsert(&header("m@2"), vec![vector("a", "h1")]).await?;
                    vecs.upsert(&header("m@2"), vec![vector("b", "h2")]).await?;
                    Ok(probe.query(&lock_sql, &[]).await.is_ok())
                }
            })
            .await,
        "commit",
    );
    assert!(free, "the revision row must not be held before the commit");
    assert_eq!(rev().await, r0 + 1, "one bump per committing transaction");

    let rolled = store
        .state()
        .with_lock_result("vectors-test", || {
            let vecs = Arc::clone(&vecs);
            async move {
                vecs.upsert(&header("m@2"), vec![vector("c", "h3")]).await?;
                Err::<(), _>(StoreError::message("rolled back"))
            }
        })
        .await;
    assert!(rolled.is_err());
    assert_eq!(rev().await, r0 + 1, "a rollback leaves the revision alone");
    let _ = store.close().await;
    let _ = a
        .execute(&format!("drop schema if exists {s} cascade"), &[])
        .await;
}
