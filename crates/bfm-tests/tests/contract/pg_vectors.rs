//! The PostgreSQL vector lane: the shared vector scenario against
//! `PgVectors`, plus what is PostgreSQL's own (pgvector columns in the
//! baseline, revision bumps). Depends on the environment like
//! `contract_pg_round_trip`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_engine::store::port::{StateStore, StorageLike, StoreError};
use bfm_engine::store::postgres::{Graphs, PostgresOptions, PostgresStore, open_postgres_storage};
use bfm_engine::store::postgres_vectors::ensure_vector_schema;
use bfm_engine::store::schema::CURRENT_VERSION;
use bfm_engine::store::testing::seed_nodes;
use bfm_engine::store::vectors::{AnyVectorStore, ScoredRow, SpaceHeader, VectorError, VectorRow};
use bfm_tests::conformance::{self, ok, write_in};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    let url = bfm_engine::core::compat::env_var("BFM_TEST_DATABASE_URL");
    if url.is_none() {
        eprintln!("note: PostgreSQL vector lane skipped (set BFM_TEST_DATABASE_URL)");
    }
    url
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
            pool_max: None,
        })
        .await,
        "open",
    )
}

async fn vectors(store: &PostgresStore) -> AnyVectorStore {
    AnyVectorStore::Postgres(ok(ensure_vector_schema(store).await, "ensure"))
}

async fn finish(url: &str, schema: &str, store: PostgresStore) {
    let _ = store.close().await;
    let _ = admin(url)
        .await
        .batch_execute(&format!("drop schema if exists {schema} cascade"))
        .await;
}

fn header(id: &str, model: &str, dims: u32) -> SpaceHeader {
    SpaceHeader {
        id: id.to_owned(),
        model: model.to_owned(),
        dimensions: dims,
        revision: None,
    }
}

fn row(space: &str, id: &str, v: &[f32]) -> VectorRow {
    VectorRow {
        space_id: space.to_owned(),
        hash: None,
        memory_id: id.to_owned(),
        v: v.to_vec(),
    }
}

fn ranked(hits: &[ScoredRow]) -> Vec<(&str, i64)> {
    hits.iter()
        .map(|h| (h.memory_id.as_str(), (h.score * 1000.0).round() as i64))
        .collect()
}

async fn nearest(vecs: &AnyVectorStore, space: &str, q: &[f32]) -> Vec<ScoredRow> {
    ok(vecs.search(space, q, 10).await, "search")
}

#[tokio::test]
async fn vectors_conform() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    let state = store.state();
    let rev = ok(state.revision().await, "revision");
    conformance::vectors_upsert_search_and_forget(
        &store.storage(),
        &AnyVectorStore::Postgres(vecs),
    )
    .await;
    assert_ne!(ok(state.revision().await, "revision"), rev);
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn the_baseline_holds_pgvector_columns() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let a = admin(&url).await;
    let row = a
        .query_one(
            &format!(
                "select version, (select udt_name::text from information_schema.columns \
                 where table_schema = '{s}' and table_name = 'vectors' and column_name = 'embedding'), \
                 (select count(*) from information_schema.tables where table_schema = '{s}' \
                 and table_name in ('vectors', 'vector_spaces')) from {s}.schema_version"
            ),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(row.get::<_, i32>(0), CURRENT_VERSION);
    assert_eq!(row.get::<_, String>(1), "vector");
    assert_eq!(row.get::<_, i64>(2), 2, "the tables live in the schema");
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn the_vector_revision_is_bumped_only_at_the_commit() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = Arc::new(vectors(&store).await);
    let a = admin(&url).await;
    let rev = || async {
        a.query_one(
            &format!("select vector_revision from {s}.schema_version"),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .get::<_, i64>(0)
    };
    seed_nodes(&store.storage(), &["t1", "t2", "t3"]).await;
    let r0 = rev().await;
    let probe = admin(&url).await;
    let lock_sql = format!("select vector_revision from {s}.schema_version for update nowait");
    let space = header("m@2", "m", 2);
    let free = ok(
        store
            .state()
            .with_lock_result("vectors-test", || {
                let vecs = Arc::clone(&vecs);
                let space = space.clone();
                async move {
                    for id in ["t1", "t2"] {
                        vecs.upsert(&space, vec![row("m@2", id, &[1.0, 0.0])])
                            .await?;
                    }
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
            let space = space.clone();
            async move {
                vecs.upsert(&space, vec![row("m@2", "t3", &[1.0, 0.0])])
                    .await?;
                Err::<(), _>(StoreError::message("rolled back"))
            }
        })
        .await;
    assert!(rolled.is_err());
    assert_eq!(rev().await, r0 + 1, "a rollback leaves the revision alone");
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_space_never_changes_once_created() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    seed_nodes(&store.storage(), &["a", "b"]).await;
    let made = header("shared", "first-model", 2);
    ok(
        vecs.upsert(&made, vec![row("shared", "a", &[1.0, 0.0])])
            .await,
        "create",
    );

    for other in [
        header("shared", "first-model", 3),
        header("shared", "second-model", 2),
        SpaceHeader {
            revision: Some("r2".to_owned()),
            ..made.clone()
        },
    ] {
        let v = vec![1.0; other.dimensions as usize];
        let refused = vecs.upsert(&other, vec![row("shared", "b", &v)]).await;
        assert!(
            matches!(refused, Err(VectorError::Space(_))),
            "{other:?}: {refused:?}"
        );
    }
    assert_eq!(ok(vecs.space("shared").await, "space"), Some(made.clone()));
    assert_eq!(ok(vecs.count("shared").await, "count"), 1);

    ok(
        vecs.upsert(&made, vec![row("shared", "b", &[0.0, 1.0])])
            .await,
        "the same space takes more rows",
    );
    let next = header("second-model@2", "second-model", 2);
    ok(
        vecs.upsert(&next, vec![row(&next.id, "b", &[1.0, 0.0])])
            .await,
        "a new model is a new space",
    );
    assert_eq!(
        ranked(&nearest(&vecs, "shared", &[1.0, 0.0]).await),
        [("a", 1000), ("b", 0)]
    );
    assert_eq!(
        ranked(&nearest(&vecs, &next.id, &[1.0, 0.0]).await),
        [("b", 1000)]
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_vector_no_space_can_rank_is_refused_before_any_statement() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    let space = header("m@2", "m", 2);
    ok(store.close().await, "close");

    for bad in [
        vec![f32::NAN, 1.0],
        vec![f32::INFINITY, 1.0],
        vec![f32::NEG_INFINITY, 1.0],
        vec![0.0, 0.0],
        vec![1.0],
        vec![1.0, 0.0, 0.0],
    ] {
        let refused = vecs.upsert(&space, vec![row("m@2", "turn-1", &bad)]).await;
        assert!(
            matches!(refused, Err(VectorError::Invalid(_))),
            "{bad:?}: {refused:?}"
        );
    }
    let elsewhere = vecs
        .upsert(&space, vec![row("n@2", "turn-1", &[1.0, 0.0])])
        .await;
    assert!(matches!(elsewhere, Err(VectorError::Invalid(_))));
    let sound = vecs
        .upsert(&space, vec![row("m@2", "turn-1", &[1.0, 0.0])])
        .await;
    assert!(
        matches!(sound, Err(VectorError::Store(_))),
        "a sound vector reaches the closed store: {sound:?}"
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_node_vector_needs_its_node_and_goes_with_it() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    let storage = store.storage();
    let space = header("m@2", "m", 2);
    let _ = ok(
        storage.write_memory(write_in("kept", "default")).await,
        "write",
    );
    let _ = ok(
        storage.write_memory(write_in("gone", "default")).await,
        "write",
    );

    let orphan = vecs
        .upsert(
            &space,
            vec![
                row("m@2", "kept", &[1.0, 0.0]),
                row("m@2", "absent", &[1.0, 0.0]),
            ],
        )
        .await;
    assert!(matches!(orphan, Err(VectorError::NoNode(_))), "{orphan:?}");
    assert_eq!(ok(vecs.space("m@2").await, "space"), None);
    assert_eq!(
        ok(vecs.count("m@2").await, "count"),
        0,
        "a refused write stores no row of its batch"
    );

    ok(
        vecs.upsert(
            &space,
            vec![
                row("m@2", "kept", &[1.0, 0.0]),
                row("m@2", "gone", &[0.6, 0.8]),
            ],
        )
        .await,
        "upsert",
    );
    assert_eq!(
        ranked(&nearest(&vecs, "m@2", &[1.0, 0.0]).await),
        [("kept", 1000), ("gone", 600)]
    );

    assert!(ok(storage.erase_node("gone").await, "erase"));
    assert_eq!(
        ranked(&nearest(&vecs, "m@2", &[1.0, 0.0]).await),
        [("kept", 1000)],
        "a removed node takes its vectors along"
    );
    assert_eq!(ok(vecs.count("m@2").await, "count"), 1);
    assert!(ok(storage.erase_node("kept").await, "erase"));
    assert!(nearest(&vecs, "m@2", &[1.0, 0.0]).await.is_empty());
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn two_graphs_hold_one_space_id_at_different_widths() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let graphs = Graphs::new(store.clone());
    let other = ok(graphs.create_graph("other").await, "create");
    let (here, there) = (vectors(&store).await, vectors(&other).await);
    seed_nodes(&store.storage(), &["n1"]).await;
    seed_nodes(&other.storage(), &["n1", "n2"]).await;

    let (narrow, wide) = (header("shared", "m", 2), header("shared", "big", 3));
    ok(
        here.upsert(&narrow, vec![row("shared", "n1", &[1.0, 0.0])])
            .await,
        "default",
    );
    ok(
        there
            .upsert(
                &wide,
                vec![
                    row("shared", "n1", &[0.0, 0.0, 1.0]),
                    row("shared", "n2", &[0.0, 1.0, 0.0]),
                ],
            )
            .await,
        "other",
    );
    assert_eq!(
        ok(here.space("shared").await, "space"),
        Some(narrow.clone())
    );
    assert_eq!(ok(there.space("shared").await, "space"), Some(wide.clone()));
    assert_eq!(
        ranked(&nearest(&here, "shared", &[1.0, 0.0]).await),
        [("n1", 1000)]
    );
    assert_eq!(
        ranked(&nearest(&there, "shared", &[0.0, 1.0, 0.0]).await),
        [("n2", 1000), ("n1", 0)]
    );
    let crossed = here
        .upsert(&wide, vec![row("shared", "n1", &[0.0, 0.0, 1.0])])
        .await;
    assert!(matches!(crossed, Err(VectorError::Space(_))), "{crossed:?}");

    assert_eq!(graphs.drop_graph("other").await.ok(), Some(true));
    assert_eq!(
        ranked(&nearest(&here, "shared", &[1.0, 0.0]).await),
        [("n1", 1000)],
        "dropping a graph leaves the other's vectors"
    );
    finish(&url, &s, store).await;
}
