//! `memory embeddings rebuild` over every driver: the same script on the
//! filesystem sidecar, SQLite, and PostgreSQL when `MEMORY_TEST_DATABASE_URL`
//! is set. A scripted embedder stands in for the provider.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_core::types::{MemoryFile, MemoryWrite};
use memory_service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
};
use memory_service::embeddings_rebuild::{Outcome, RebuildDeps, RebuildOpts, rebuild};
use memory_service::llm::TransportFuture;
use memory_service::vector_store::vector_store_for;
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;
use memory_store::postgres::{PostgresOptions, open_postgres_storage};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::registry::{AnyStateStore, bind_state_store, vector_store_at};
use memory_store::sqlite::{DEFAULT_FILE, open_sqlite};
use memory_store::vectors::AnyVectorStore;
use memory_tests::conformance::{memory, ok};
use memory_tests::temp_dir;
use tokio_postgres::NoTls;

fn space(model: &str) -> EmbeddingSpace {
    make_space(model, 3.0, None).unwrap_or_else(|e| panic!("{e}"))
}

#[derive(Clone, Copy)]
enum Plan {
    Healthy,
    FailFromCall(usize),
    RateLimitFirst(usize),
}

struct Scripted {
    space: EmbeddingSpace,
    plan: Mutex<Plan>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(plan: Plan) -> Self {
        Self {
            space: space("new-model"),
            plan: Mutex::new(plan),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Embeddings for Scripted {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Ok(self.space.clone())
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let plan = *self.plan.lock().unwrap_or_else(|e| e.into_inner());
        Box::pin(async move {
            match plan {
                Plan::FailFromCall(k) if n >= k => {
                    return Err(EmbeddingError::rejected("provider is down").with_status(500));
                }
                Plan::RateLimitFirst(k) if n <= k => {
                    return Err(EmbeddingError::rejected("slow down")
                        .with_status(429)
                        .with_retry_after(Some(2)));
                }
                _ => {}
            }
            Ok(texts
                .iter()
                .map(|t| vec![1.0, t.len() as f64, 0.5])
                .collect())
        })
    }
}

async fn seed<S: StorageLike>(storage: &S, ns: &str, contents: &[&str]) {
    for (i, content) in contents.iter().enumerate() {
        ok(
            storage
                .write_memory(MemoryWrite {
                    frontmatter: memory(&format!("{ns}-{i}"), ns),
                    content: (*content).to_owned(),
                })
                .await,
            "seed",
        );
    }
}

async fn seed_forgotten<S: StorageLike>(storage: &S, ns: &str) {
    let mut fm = memory(&format!("{ns}-gone"), ns);
    fm.set("status", "forgotten");
    ok(
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: "removed on purpose".to_owned(),
            })
            .await,
        "seed forgotten",
    );
}

fn opts(ns: &str, batch: usize) -> RebuildOpts {
    RebuildOpts {
        namespaces: vec![ns.to_owned()],
        batch,
        dry_run: false,
        prune_old: false,
        backoff_base_ms: 1,
    }
}

async fn run<S: StorageLike>(storage: &S, dir: &Path, emb: &Scripted, o: &RebuildOpts) -> Outcome {
    let deps = RebuildDeps {
        storage,
        data_dir: dir,
        embeddings: emb,
    };
    rebuild(&deps, o, &mut |_| {}).await
}

async fn gap<S: StorageLike>(storage: &S, dir: &Path, ns: &str) -> usize {
    let all: Vec<MemoryFile> = ok(storage.read_all_memories(Some(ns)).await, "read");
    let items: Vec<(String, String)> = all
        .iter()
        .filter(|f| {
            !matches!(
                f.frontmatter.get("status").and_then(|v| v.as_str()),
                Some("forgotten")
            )
        })
        .map(|f| {
            (
                f.frontmatter.id().unwrap_or_default().to_owned(),
                f.content.clone(),
            )
        })
        .collect();
    vector_store_for(dir, ns, &space("new-model"))
        .missing(&items)
        .await
        .len()
}

async fn old_rows(dir: &Path, ns: &str) -> u64 {
    match vector_store_at(dir) {
        Some(db) => db.count(ns, &space("old-model").id).await.unwrap_or(0),
        None => 0,
    }
}

async fn put_old(dir: &Path, ns: &str, contents: &[&str]) {
    let rows: Vec<(String, String, Vec<f64>)> = contents
        .iter()
        .enumerate()
        .map(|(i, c)| (format!("{ns}-{i}"), (*c).to_owned(), vec![0.0, 1.0, 0.0]))
        .collect();
    vector_store_for(dir, ns, &space("old-model"))
        .upsert(&rows)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
}

async fn script<S: StorageLike>(storage: &S, dir: &Path, db: bool) {
    let five = [
        "alpha one",
        "beta two",
        "gamma three",
        "delta four",
        "epsilon five",
    ];

    seed(storage, "full", &five).await;
    seed_forgotten(storage, "full").await;
    let healthy = Scripted::new(Plan::Healthy);
    let mut dry = opts("full", 2);
    dry.dry_run = true;
    let out = run(storage, dir, &healthy, &dry).await;
    let r = &out.reports[0];
    assert_eq!(
        (r.eligible, r.present, r.embedded, r.remaining),
        (5, 0, 0, 5),
        "dry run counts"
    );
    assert_eq!(
        (healthy.calls(), gap(storage, dir, "full").await),
        (0, 5),
        "dry run wrote nothing"
    );

    let out = run(storage, dir, &healthy, &opts("full", 2)).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let r = &out.reports[0];
    assert_eq!(
        (r.eligible, r.embedded, r.remaining),
        (5, 5, 0),
        "full rebuild"
    );
    assert_eq!(healthy.calls(), 3, "five memories at two per request");
    assert_eq!(gap(storage, dir, "full").await, 0);
    let hits = vector_store_for(dir, "full", &space("new-model"))
        .search(&[1.0, 9.0, 0.5], 3)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hits.len(), 3, "search answers from the new space");

    let again = run(storage, dir, &healthy, &opts("full", 2)).await;
    let r = &again.reports[0];
    assert_eq!(
        (r.present, r.embedded),
        (5, 0),
        "a second run skips what exists"
    );
    assert_eq!(healthy.calls(), 3, "and embeds nothing");

    seed(storage, "resume", &five).await;
    let flaky = Scripted::new(Plan::FailFromCall(2));
    let out = run(storage, dir, &flaky, &opts("resume", 2)).await;
    let r = &out.reports[0];
    assert!(out.error.is_some(), "the second request keeps failing");
    assert_eq!(
        (r.embedded, r.remaining),
        (2, 3),
        "the first batch was kept"
    );
    assert_eq!(gap(storage, dir, "resume").await, 3);
    let fixed = Scripted::new(Plan::Healthy);
    let out = run(storage, dir, &fixed, &opts("resume", 2)).await;
    let r = &out.reports[0];
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        (r.present, r.embedded, r.remaining),
        (2, 3, 0),
        "a re-run continues"
    );

    seed(storage, "limited", &five).await;
    let limited = Scripted::new(Plan::RateLimitFirst(2));
    let out = run(storage, dir, &limited, &opts("limited", 64)).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.reports[0].embedded, 5);
    assert_eq!(
        limited.calls(),
        3,
        "two 429s are waited out, then the batch lands"
    );

    seed(storage, "dup", &["same words", "same words", "other words"]).await;
    put_old(dir, "dup", &["same words", "same words", "other words"]).await;
    let mut prune = opts("dup", 64);
    prune.prune_old = true;
    let out = run(storage, dir, &Scripted::new(Plan::Healthy), &prune).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let r = &out.reports[0];
    assert_eq!(
        (r.eligible, r.embedded, r.remaining),
        (2, 2, 0),
        "identical text shares one vector and counts once"
    );
    let again = run(
        storage,
        dir,
        &Scripted::new(Plan::Healthy),
        &opts("dup", 64),
    )
    .await;
    assert_eq!(
        (again.reports[0].present, again.reports[0].embedded),
        (2, 0),
        "a second run finds nothing to do"
    );
    if db {
        assert_eq!(
            old_rows(dir, "dup").await,
            0,
            "the complete space is pruned"
        );
    }

    seed(storage, "prune", &five).await;
    put_old(dir, "prune", &five).await;
    let mut prune = opts("prune", 64);
    prune.prune_old = true;
    let mut preview = prune.clone();
    preview.dry_run = true;
    let kept = Scripted::new(Plan::Healthy);
    let out = run(storage, dir, &kept, &preview).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    if db {
        assert_eq!(out.reports[0].pruned, 5, "the preview counts the old rows");
        assert_eq!(old_rows(dir, "prune").await, 5, "and removes none");
    }
    let out = run(storage, dir, &kept, &prune).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(gap(storage, dir, "prune").await, 0);
    if db {
        assert_eq!(out.reports[0].pruned, 5);
        assert_eq!(old_rows(dir, "prune").await, 0, "old space removed");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_filesystem_sidecar() {
    let dir = temp_dir("memory-rebuild-fs-");
    let storage = FsStorage::new(dir.path());
    ok(storage.ensure_directories().await, "dirs");
    script(&storage, dir.path(), false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite() {
    let dir = temp_dir("memory-rebuild-sqlite-");
    let db = open_sqlite(&dir.path().join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
    let binding = bind_state_store(
        dir.path(),
        AnyStateStore::Sqlite(db.state()),
        Some(AnyVectorStore::Sqlite(db.vectors())),
    );
    script(&db.storage(), dir.path(), true).await;
    drop(binding);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres() {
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
    let schema = format!("test_rb_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst));
    let dir = temp_dir("memory-rebuild-pg-");
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let vectors = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let binding = bind_state_store(
        dir.path(),
        AnyStateStore::Postgres(store.state()),
        Some(AnyVectorStore::Postgres(vectors)),
    );
    script(&store.storage(), dir.path(), true).await;
    drop(binding);
    let _ = store.close().await;
    if let Ok((client, conn)) = tokio_postgres::connect(&url, NoTls).await {
        tokio::spawn(conn);
        let _ = client
            .execute(&format!("drop schema if exists {schema} cascade"), &[])
            .await;
    }
}
