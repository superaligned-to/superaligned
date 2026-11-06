//! The service vector store over every driver: one script of upserts,
//! lookups, searches, forgets, a namespace move and a space switch, run against
//! the filesystem sidecar (the oracle), SQLite, and PostgreSQL when
//! `MEMORY_TEST_DATABASE_URL` is set. Each driver's transcript must equal the
//! sidecar's.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_service::embeddings::{EmbeddingSpace, make_space};
use memory_service::vector_store::{
    ScoredId, VectorStore, import_pg_sidecars, search_sidecars, sidecar_path, vector_store_for,
};
use memory_store::port::StateStore as _;
use memory_store::postgres::{PostgresOptions, open_postgres_storage};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::registry::{AnyStateStore, bind_state_store};
use memory_store::sqlite::{DEFAULT_FILE, open_sqlite};
use memory_store::vectors::AnyVectorStore;
use memory_tests::temp_dir;
use tokio_postgres::NoTls;

fn space(rev: Option<&str>) -> EmbeddingSpace {
    make_space("fixture-model", 3.0, rev).unwrap_or_else(|e| panic!("{e}"))
}

fn rows(items: &[(&str, &str, [f64; 3])]) -> Vec<(String, String, Vec<f64>)> {
    items
        .iter()
        .map(|(id, c, v)| ((*id).to_owned(), (*c).to_owned(), v.to_vec()))
        .collect()
}

fn hits(res: Result<Vec<ScoredId>, String>) -> String {
    match res {
        Ok(h) => h
            .iter()
            .map(|h| format!("{}={:.6}", h.id, h.score))
            .collect::<Vec<_>>()
            .join(","),
        Err(e) => format!("err: {e}"),
    }
}

async fn script(dir: &Path) -> Vec<String> {
    let base = space(None);
    let team = vector_store_for(dir, "team", &base);
    let other = vector_store_for(dir, "other", &base);
    let mut out = Vec::new();
    team.upsert(&rows(&[
        ("m1", "alpha", [1.0, 0.0, 0.0]),
        ("m2", "beta", [0.0, 1.0, 0.0]),
        ("m3", "gamma", [0.5, 0.5, 0.0]),
        ("m4", "delta", [1.0, 0.0, 0.0]),
    ]))
    .await
    .unwrap_or_else(|e| panic!("{}", e.message));
    other
        .upsert(&rows(&[("m5", "epsilon", [0.75, 0.25, 0.0])]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let wide = vec![("m9".to_owned(), "x".to_owned(), vec![1.0, 0.0])];
    out.push(format!(
        "wrong width refused: {}",
        team.upsert(&wide).await.is_err()
    ));

    let items = [
        ("m1".to_owned(), "alpha".to_owned()),
        ("mX".to_owned(), "beta".to_owned()),
        ("m7".to_owned(), "never".to_owned()),
    ];
    let mut missing: Vec<String> = team
        .missing(&items)
        .await
        .into_iter()
        .map(|m| m.0)
        .collect();
    missing.sort();
    out.push(format!("missing: {missing:?}"));
    let mut known: Vec<(String, Vec<f64>)> = team.vectors_for(&items).await.into_iter().collect();
    known.sort_by(|a, b| a.0.cmp(&b.0));
    out.push(format!("vectors_for: {known:?}"));

    out.push(format!(
        "team: {}",
        hits(team.search(&[1.0, 0.0, 0.0], 3).await)
    ));
    let set = ["team".to_owned(), "other".to_owned()];
    out.push(format!(
        "both: {}",
        hits(search_sidecars(dir, &set, &base, &[1.0, 0.0, 0.0], 10).await)
    ));
    out.push(format!("dims: {}", hits(team.search(&[1.0, 0.0], 3).await)));
    out.push(format!(
        "zero limit: {}",
        hits(team.search(&[1.0, 0.0, 0.0], 0).await)
    ));

    team.forget("m2").await;
    out.push(format!(
        "forgot m2: {}",
        hits(team.search(&[0.0, 1.0, 0.0], 10).await)
    ));

    team.forget("m3").await;
    other
        .upsert(&rows(&[("m3", "gamma", [0.5, 0.5, 0.0])]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    out.push(format!(
        "moved m3: {}",
        hits(search_sidecars(dir, &set, &base, &[0.0, 1.0, 0.0], 10).await)
    ));

    let next = space(Some("r2"));
    let moved = VectorStore::open(dir, "team", &next);
    out.push(format!("reembed: {}", moved.needs_reembedding().await));
    out.push(format!(
        "stale: {}",
        hits(moved.search(&[1.0, 0.0, 0.0], 3).await)
    ));
    out.push(format!(
        "stale set: {}",
        hits(search_sidecars(dir, &set, &next, &[1.0, 0.0, 0.0], 3).await)
    ));
    moved
        .upsert(&rows(&[("m1", "alpha", [0.0, 0.0, 1.0])]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    out.push(format!(
        "reembed after: {}",
        moved.needs_reembedding().await
    ));
    out.push(format!(
        "new space: {}",
        hits(moved.search(&[0.0, 0.0, 1.0], 3).await)
    ));
    out
}

#[tokio::test]
async fn every_driver_answers_like_the_sidecar() {
    let fs = temp_dir("memory-vec-fs-");
    let want = script(fs.path()).await;
    assert!(sidecar_path(fs.path(), "team").exists());

    let lite = temp_dir("memory-vec-sqlite-");
    let db = open_sqlite(&lite.path().join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
    let binding = bind_state_store(
        lite.path(),
        AnyStateStore::Sqlite(db.state()),
        Some(AnyVectorStore::Sqlite(db.vectors())),
        None,
    );
    assert_eq!(script(lite.path()).await, want, "sqlite");
    assert!(!sidecar_path(lite.path(), "team").exists());
    drop(binding);

    let Some(url) = std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("note: PostgreSQL driver skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let schema = format!("test_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst));
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let vecs = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mode = vecs.mode().as_str();
    let pg = temp_dir("memory-vec-pg-");
    let binding = bind_state_store(
        pg.path(),
        AnyStateStore::Postgres(store.state()),
        Some(AnyVectorStore::Postgres(vecs)),
        None,
    );
    let got = script(pg.path()).await;
    drop(binding);
    let _ = store.close().await;
    if let Ok((client, conn)) = tokio_postgres::connect(&url, NoTls).await {
        tokio::spawn(conn);
        let _ = client
            .execute(&format!("drop schema if exists {schema} cascade"), &[])
            .await;
    }
    assert_eq!(got, want, "postgres ({mode})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_postgres_state_table_sidecar_moves_into_the_vector_tables() {
    let Some(url) = std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("note: PostgreSQL driver skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let schema = format!("test_sidecar_{nanos:x}");
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let state = store.state();
    let key = "team/vectors.jsonl";
    let raw = concat!(
        r#"{"version":2,"space":{"id":"s1","model":"fixture-model","dimensions":3}}"#,
        "\n",
        r#"{"hash":"h1","id":"m1","v":[1,0,0]}"#,
        "\n",
        r#"{"hash":"h2","id":"m2","v":[0,1,0]}"#,
        "\n"
    );
    state
        .write(key, raw)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let vecs = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let n = import_pg_sidecars(&state, &vecs)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let count = vecs
        .count("team", "s1")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let left = state.read(key).await.unwrap_or_else(|e| panic!("{e}"));
    let again = import_pg_sidecars(&state, &vecs)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = store.close().await;
    if let Ok((client, conn)) = tokio_postgres::connect(&url, NoTls).await {
        tokio::spawn(conn);
        let _ = client
            .execute(&format!("drop schema if exists {schema} cascade"), &[])
            .await;
    }
    assert_eq!((n, count, left, again), (1, 2, None, 0));
}
