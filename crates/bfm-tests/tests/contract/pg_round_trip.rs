//! The PostgreSQL contract lane. No mocks for the store.
//!
//! The scenarios cover the store contract against the Rust backend, plus the
//! `sslmode` translations, the migration ladder's version-1 upgrade, and the
//! lock behavior of a pending transaction. Every test talks to the real
//! server named by the environment; nothing here mocks a database.
//!
//! The lane depends on the environment exactly as the Node suites are:
//!
//! ```text
//! BFM_TEST_DATABASE_URL   postgres://user:password@host:port/db
//! ```
//!
//! CI sets it (`ci.yml`, PostgreSQL 18); without it each test prints exactly
//! what did not run and returns.
//!
//! Scaffolding connections (creating and dropping test schemas, recreating a
//! version-1 payload) are plaintext, as the Node tests' `postgres(url)` admin
//! handle is; the store's own `sslmode` handling is exercised by
//! `sslmode_modes_are_the_node_ones` through the store surface.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bfm_engine::core::graph::build::{GraphFacts, graph_facts};
use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use bfm_engine::store::cache::{AnyCache, MemoryCache, MemoryCacheOptions};
use bfm_engine::store::port::{MemoryPatch, StateStore, StorageLike, StoreError};
use bfm_engine::store::postgres::{
    PostgresOptions, PostgresStore, open_postgres_storage, open_postgres_storage_backed,
};
use bfm_engine::store::registry::{
    AnyStateStore, bind_state_store, list_state_files, read_state, write_state_file,
};
use serde_json::Value;
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    bfm_engine::core::compat::env_var("BFM_TEST_DATABASE_URL")
}

/// A unique schema suffix: time plus a process-local counter, lowercase hex,
/// so it satisfies the schema-name rule.
fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{:x}{:x}", nanos, COUNTER.fetch_add(1, Ordering::SeqCst))
}

/// The scaffolding connection: plaintext, `postgres(url)` in the Node suite.
async fn admin_client(url: &str) -> Client {
    let mut config: Config = url
        .parse()
        .unwrap_or_else(|error| panic!("the test DSN does not parse: {error}"));
    config.ssl_mode(SslMode::Disable);
    let (client, connection) = config
        .connect(NoTls)
        .await
        .unwrap_or_else(|error| panic!("the admin connection failed: {error}"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// The statements that put a current schema's records back in the `memories`
/// table of the versions before the graph, and drop every later table.
fn before_the_graph(schema: &str) -> Vec<String> {
    let mut out = vec![
        format!(
            "create table {schema}.memories (id text primary key, namespace text not null default 'default', frontmatter jsonb not null, content text not null)"
        ),
        format!(
            "insert into {schema}.memories(id, frontmatter, content) \
             select id, properties || provenance || jsonb_build_object('id', id, 'category', type), content \
             from {schema}.nodes where revision_to is null"
        ),
    ];
    for table in [
        "community_memberships",
        "community_levels",
        "community_runs",
        "graph_projections",
        "vectors",
        "vector_spaces",
        "entity_relations",
        "ingest_queue",
        "graph_edges",
        "graph_nodes",
        "edges",
        "node_counters",
        "node_tombstones",
        "nodes",
        "node_ids",
    ] {
        out.push(format!("drop table {schema}.{table}"));
    }
    out.push(format!(
        "alter table {schema}.schema_version drop column if exists vector_mode, drop column if exists vector_revision"
    ));
    out
}

async fn drop_schema(admin: &Client, schema: &str) {
    let _ = admin
        .execute(&format!("drop schema if exists {schema} cascade"), &[])
        .await;
}

fn ok<T>(result: Result<T, StoreError>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

fn memory(id: &str, namespace: &str) -> MemoryFrontmatter {
    MemoryFrontmatter::new(
        id,
        "fact",
        "2026-09-20T00:00:00Z",
        "2026-09-20T00:00:00Z",
        "test",
        namespace,
    )
}

fn write(id: &str, namespace: &str, content: &str) -> MemoryWrite {
    MemoryWrite {
        frontmatter: memory(id, namespace),
        content: content.to_owned(),
    }
}

fn patch(entries: &[(&str, Value)]) -> MemoryPatch {
    let mut patch = MemoryPatch::new();
    for (key, value) in entries {
        patch.set(*key, value.clone());
    }
    patch
}

fn revision_number(value: &str) -> u64 {
    value
        .rsplit(':')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("{value} does not end in a revision number"))
}

struct NoopBackup;

impl bfm_engine::store::upgrade::Backup for NoopBackup {
    fn take<'a>(
        &'a self,
        _old: &'a bfm_engine::store::upgrade::Old,
    ) -> bfm_engine::store::backup::BoxFut<'a, Result<String, bfm_engine::store::port::StoreError>>
    {
        Box::pin(async { Ok("test-noop".to_owned()) })
    }
}

async fn open_backed(url: &str, schema: &str, cache: Option<Arc<AnyCache>>) -> PostgresStore {
    match open_postgres_storage_backed(
        PostgresOptions {
            url: url.to_owned(),
            schema: Some(schema.to_owned()),
            cache,
            pool_max: None,
        },
        &NoopBackup,
    )
    .await
    {
        Ok(store) => store,
        Err(error) => panic!("open {schema}: {error}"),
    }
}

async fn open(url: &str, schema: &str, cache: Option<Arc<AnyCache>>) -> PostgresStore {
    match open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache,
        pool_max: None,
    })
    .await
    {
        Ok(store) => store,
        Err(error) => panic!("open {schema}: {error}"),
    }
}

async fn access_count(store: &PostgresStore, id: &str) -> f64 {
    let file = ok(store.storage().get_memory_by_id(id, None).await, "get")
        .unwrap_or_else(|| panic!("{id} must exist"));
    file.frontmatter
        .get("accessCount")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// The Node suite's first test: durability, isolation, concurrency, rollback,
/// and cache coherence across two stores sharing one cache.
#[tokio::test]
async fn durability_isolation_concurrency_and_cache_coherence() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let cache = Arc::new(AnyCache::Memory(MemoryCache::new(
        MemoryCacheOptions::default(),
    )));
    let a = open(&url, &schema, Some(Arc::clone(&cache))).await;
    let b = open(&url, &schema, Some(Arc::clone(&cache))).await;

    let locator = ok(
        a.storage()
            .write_memory(write("one", "alpha", " Example "))
            .await,
        "write",
    )
    .to_string_lossy()
    .into_owned();

    // A dedicated revision separates hot projections from queue writes.
    let projection = ok(a.state().projection_revision().await, "projection")
        .unwrap_or_else(|| panic!("the postgres state store answers a projection revision"));
    ok(
        a.state().append("alpha/ingest-log.jsonl", "{}\n").await,
        "append queue",
    );
    ok(
        a.storage()
            .record_access("absent", "2026-09-21T00:00:00Z")
            .await,
        "access on an unknown id",
    );
    assert_eq!(
        ok(a.state().projection_revision().await, "projection"),
        Some(projection.clone()),
        "a queue write and a no-op access must not move the projection revision"
    );

    // The other store reads the trimmed body (the writer trims, as Node does).
    let read = ok(b.storage().get_memory_by_id("one", None).await, "get")
        .unwrap_or_else(|| panic!("one must exist"));
    assert_eq!(read.content, "Example");

    // Twenty concurrent bumps across the two stores, none lost.
    let mut bumps = Vec::new();
    for index in 0..20 {
        let storage = if index % 2 == 0 {
            a.storage()
        } else {
            b.storage()
        };
        bumps.push(tokio::spawn(async move {
            storage.record_access("one", "2026-09-21T00:00:00Z").await
        }));
    }
    for bump in bumps {
        ok(
            bump.await.unwrap_or_else(|error| panic!("{error}")),
            "concurrent access",
        );
    }
    assert!(b.storage().get_memory_by_id("one", None).await.is_ok());
    assert_eq!(access_count(&b, "one").await, 20.0);
    assert_eq!(
        ok(a.state().projection_revision().await, "projection"),
        Some(projection.clone()),
        "access bumps are not projection moves"
    );

    // An aliases append *is* a projection move.
    ok(
        a.state().append("alpha/aliases.jsonl", "{}\n").await,
        "append aliases",
    );
    assert_ne!(
        ok(a.state().projection_revision().await, "projection"),
        Some(projection),
        "an aliases write must move the projection revision"
    );

    // Namespace-scoped reads, patch and clear.
    assert_eq!(
        ok(
            b.storage().read_all_memories(Some("beta")).await,
            "read beta"
        )
        .len(),
        0
    );
    ok(
        b.storage()
            .update_memory(
                "one",
                &patch(&[
                    ("tags", Value::Array(vec![Value::from("fresh")])),
                    ("supersededBy", Value::from("other")),
                ]),
                &[],
            )
            .await,
        "patch",
    );
    let patched = ok(a.storage().get_memory_by_id("one", None).await, "get")
        .unwrap_or_else(|| panic!("one must exist"));
    assert_eq!(
        patched.frontmatter.get("tags").and_then(Value::as_array),
        Some(&vec![Value::from("fresh")])
    );
    ok(
        b.storage()
            .update_memory("one", &MemoryPatch::new(), &["supersededBy"])
            .await,
        "clear",
    );
    let cleared = ok(
        a.storage()
            .read_memory_by_locator(Path::new(&locator))
            .await,
        "read by locator",
    )
    .unwrap_or_else(|| panic!("the locator must read"));
    assert_eq!(cleared.frontmatter.superseded_by(), None);

    // A locator this store never issued is refused, not answered "absent".
    let error = a
        .storage()
        .read_memory_by_locator(Path::new("../../bad"))
        .await
        .err()
        .unwrap_or_else(|| panic!("a foreign locator must be refused"));
    assert!(
        error
            .to_string()
            .contains("Memory locator does not belong to this PostgreSQL store"),
        "{error}"
    );

    // An id that belongs to another namespace cannot be re-written.
    let error = a
        .storage()
        .write_memory(write("one", "beta", " Example "))
        .await
        .err()
        .unwrap_or_else(|| panic!("a namespace conflict must be refused"));
    assert_eq!(
        error.to_string(),
        "Memory id already belongs to another namespace"
    );

    // State: writes, parallel appends, reset-then-append, NUL bytes.
    ok(
        a.state().write("settings/main", "base").await,
        "state write",
    );
    let mut appends = Vec::new();
    for index in 0..10 {
        let state = if index % 2 == 0 { a.state() } else { b.state() };
        appends.push(tokio::spawn(async move {
            state.append("queue/log", &format!("{index}\n")).await
        }));
    }
    for append in appends {
        ok(
            append.await.unwrap_or_else(|error| panic!("{error}")),
            "concurrent append",
        );
    }
    let queue = ok(b.state().read("queue/log").await, "read queue")
        .unwrap_or_else(|| panic!("the queue must exist"));
    assert_eq!(queue.trim().lines().count(), 10);
    ok(a.state().write("queue/log", "reset\n").await, "reset queue");
    ok(b.state().append("queue/log", "next\n").await, "append next");
    assert_eq!(
        ok(a.state().read("queue/log").await, "read queue").as_deref(),
        Some("reset\nnext\n")
    );
    ok(
        a.state()
            .write("binary/state", "namespace\0idempotency\n")
            .await,
        "binary write",
    );
    ok(
        b.state().append("binary/state", "next\0key\n").await,
        "binary append",
    );
    assert_eq!(
        ok(a.state().read("binary/state").await, "read binary").as_deref(),
        Some("namespace\0idempotency\nnext\0key\n"),
        "NUL separators survive the bytea columns"
    );

    // Rollback: a failed with_lock work leaves no writes and no revision move.
    let revision = ok(a.state().revision().await, "revision");
    let rolled = a
        .state()
        .with_lock_result("settings/main", || async {
            a.state().write("settings/main", "bad").await?;
            Err::<(), StoreError>(StoreError::message("rollback"))
        })
        .await;
    assert!(rolled.is_err(), "the work's error must surface");
    assert_eq!(
        ok(b.state().read("settings/main").await, "read settings").as_deref(),
        Some("base")
    );
    assert_eq!(ok(b.state().revision().await, "revision"), revision);

    // A panic inside the infallible with_lock rolls back too, and the store
    // stays usable (the panicked transaction's connection is retired).
    let state = a.state();
    let panicked = tokio::spawn(async move {
        state
            .with_lock::<(), _, _>("settings/main", || async {
                state
                    .write("settings/main", "worse")
                    .await
                    .unwrap_or_else(|error| panic!("write: {error}"));
                panic!("rollback");
            })
            .await
    });
    assert!(panicked.await.is_err(), "the panic must propagate");
    assert_eq!(
        ok(b.state().read("settings/main").await, "read settings").as_deref(),
        Some("base"),
        "a panicked transaction must not commit"
    );
    assert_eq!(ok(b.state().revision().await, "revision"), revision);

    // One with_lock batch is one revision move, however many writes it makes.
    let before = revision_number(&ok(a.state().revision().await, "revision"));
    let before_projection = revision_number(
        &ok(a.state().projection_revision().await, "projection")
            .unwrap_or_else(|| panic!("projection")),
    );
    ok(
        a.state()
            .with_lock_result("batch", || async {
                a.state().write("batch/first", "one").await?;
                a.state().append("alpha/aliases.jsonl", "{}\n").await?;
                a.state().write("batch/second", "two").await?;
                Ok(())
            })
            .await,
        "batch",
    );
    assert_eq!(
        revision_number(&ok(a.state().revision().await, "revision")),
        before + 1,
        "a batch is one revision bump"
    );
    assert_eq!(
        revision_number(
            &ok(a.state().projection_revision().await, "projection")
                .unwrap_or_else(|| panic!("projection"))
        ),
        before_projection + 1,
        "a batch touching aliases is one projection bump"
    );

    // The advisory lock serializes a read/modify/write across both stores.
    ok(a.state().write("counter", "0").await, "counter");
    let mut increments = Vec::new();
    for index in 0..10 {
        let state = if index % 2 == 0 { a.state() } else { b.state() };
        increments.push(tokio::spawn(async move {
            state
                .with_lock_result("counter", || async {
                    let current = state
                        .read("counter")
                        .await?
                        .unwrap_or_else(|| "0".to_owned());
                    let next = current.parse::<i64>().unwrap_or(0) + 1;
                    state.write("counter", &next.to_string()).await
                })
                .await
        }));
    }
    for increment in increments {
        ok(
            increment.await.unwrap_or_else(|error| panic!("{error}")),
            "increment",
        );
    }
    assert_eq!(
        ok(b.state().read("counter").await, "read counter").as_deref(),
        Some("10")
    );
    assert_eq!(
        ok(a.state().list("queue/").await, "list"),
        ["queue/log".to_owned()]
    );

    // Close and reopen: durable rows, the byte sequence, and the counters.
    ok(a.close().await, "close a");
    let reopened = open(&url, &schema, None).await;
    assert_eq!(
        ok(reopened.state().read("counter").await, "read counter").as_deref(),
        Some("10")
    );
    assert_eq!(
        ok(reopened.state().read("binary/state").await, "read binary").as_deref(),
        Some("namespace\0idempotency\nnext\0key\n")
    );
    assert_eq!(access_count(&reopened, "one").await, 20.0);

    // Removal, then the final state.
    ok(
        b.storage().remove_memory_file(Path::new(&locator)).await,
        "remove",
    );
    assert_eq!(
        ok(b.storage().get_memory_by_id("one", None).await, "get"),
        None
    );

    ok(b.close().await, "close b");
    ok(reopened.close().await, "close reopened");
    cache.close().await;
    drop_schema(&admin, &schema).await;
}

/// The Node suite's second test: migration serialization, version isolation,
/// cached installations, the version-1 upgrade, and the newer-version refusal.
#[tokio::test]
async fn migrations_serialize_reject_future_versions_and_isolate_installations() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let other_schema = format!("{schema}_b");
    let admin = admin_client(&url).await;
    let cache = Arc::new(AnyCache::Memory(MemoryCache::new(
        MemoryCacheOptions::default(),
    )));

    // Two concurrent starts on one empty schema serialize on the advisory
    // lock; both succeed.
    let (first, second) = tokio::join!(
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: Some(Arc::clone(&cache)),
            pool_max: None,
        }),
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: Some(Arc::clone(&cache)),
            pool_max: None,
        }),
    );
    let a = first.unwrap_or_else(|error| panic!("first open: {error}"));
    let b = second.unwrap_or_else(|error| panic!("second open: {error}"));
    let other = open(&url, &other_schema, Some(Arc::clone(&cache))).await;

    // Identical ids in two installations stay isolated, and a locator from one
    // is refused by the other.
    let locator = ok(
        a.storage()
            .write_memory(write("same-id", "isolated", "installation A"))
            .await,
        "write a",
    )
    .to_string_lossy()
    .into_owned();
    ok(
        other
            .storage()
            .write_memory(write("same-id", "isolated", "installation B"))
            .await,
        "write b",
    );
    assert_eq!(
        ok(a.storage().get_memory_by_id("same-id", None).await, "get a").map(|file| file.content),
        Some("installation A".to_owned())
    );
    assert_eq!(
        ok(
            other.storage().get_memory_by_id("same-id", None).await,
            "get b"
        )
        .map(|file| file.content),
        Some("installation B".to_owned())
    );
    assert!(
        other
            .storage()
            .read_memory_by_locator(Path::new(&locator))
            .await
            .is_err(),
        "a locator from another installation must be refused"
    );
    assert_ne!(
        a.identity(),
        other.identity(),
        "each installation has its own identity"
    );

    // Nested with_lock joins the outer transaction instead of deadlocking.
    ok(
        a.state()
            .with_lock_result("nested", || async {
                a.state()
                    .with_lock_result("nested", || async {
                        a.state().append("nested", "safe").await
                    })
                    .await
            })
            .await,
        "nested lock",
    );
    assert_eq!(
        ok(b.state().read("nested").await, "read nested").as_deref(),
        Some("safe")
    );

    // A warm cache must not hide an unavailable database.
    ok(a.close().await, "close a");
    assert!(
        a.storage().get_memory_by_id("same-id", None).await.is_err(),
        "a closed installation must fail reads, even with a warm cache"
    );

    // Recreate a version-1 payload and let the ladder upgrade it: data stays,
    // and a NUL append works afterwards (the bytea conversion).
    let mut downgrade = before_the_graph(&schema);
    downgrade.extend([
        format!(
            "alter table {schema}.documents alter column body type text using convert_from(body, 'UTF8')"
        ),
        format!(
            "alter table {schema}.stream_entries alter column body type text using convert_from(body, 'UTF8')"
        ),
        format!("alter table {schema}.schema_version drop column projection_revision"),
        format!("update {schema}.schema_version set version = 1"),
    ]);
    for statement in downgrade {
        admin
            .execute(&statement, &[])
            .await
            .unwrap_or_else(|error| panic!("downgrade to version 1: {error}"));
    }
    let upgraded = open_backed(&url, &schema, None).await;
    assert_eq!(
        ok(upgraded.state().read("nested").await, "read nested").as_deref(),
        Some("safe")
    );
    ok(
        upgraded.state().append("nested", "\0preserved").await,
        "append after upgrade",
    );
    assert_eq!(
        ok(upgraded.state().read("nested").await, "read nested").as_deref(),
        Some("safe\0preserved")
    );
    assert_eq!(
        ok(
            upgraded
                .storage()
                .read_memory_by_locator(Path::new(&locator))
                .await,
            "read after upgrade"
        )
        .map(|file| file.content),
        Some("installation A".to_owned())
    );

    // A newer stored version refuses startup with the Node message shape.
    admin
        .execute(
            &format!("update {schema}.schema_version set version = 999"),
            &[],
        )
        .await
        .unwrap_or_else(|error| panic!("future version: {error}"));
    let refusal = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .err()
    .unwrap_or_else(|| panic!("a version-999 database must be refused"));
    assert_eq!(
        refusal.to_string(),
        "Unsupported PostgreSQL storage schema version: 999"
    );

    ok(b.close().await, "close b");
    ok(other.close().await, "close other");
    ok(upgraded.close().await, "close upgraded");
    cache.close().await;
    drop_schema(&admin, &schema).await;
    drop_schema(&admin, &other_schema).await;
}

async fn stored_and_derived(store: &PostgresStore) -> (Vec<GraphFacts>, Vec<GraphFacts>) {
    let ns = ["team".to_owned()];
    let sorted = |mut v: Vec<GraphFacts>| {
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    };
    let stored = ok(store.storage().graph_facts(&ns).await, "graph facts")
        .unwrap_or_else(|| panic!("PostgreSQL keeps graph rows"));
    let derived = ok(
        store.storage().read_all_memories(Some("team")).await,
        "read",
    )
    .iter()
    .filter_map(graph_facts)
    .collect();
    (sorted(stored), sorted(derived))
}

/// A version-3 store gains its graph rows on open: written in committed
/// batches, so a backfill cut short resumes on the next open, and a complete
/// one is left alone.
#[tokio::test]
async fn opening_a_version_three_store_backfills_its_graph_and_resumes() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    ok(open(&url, &schema, None).await.close().await, "close fresh");
    let mut downgrade = before_the_graph(&schema);
    downgrade.extend([
        format!("update {schema}.schema_version set version = 3"),
        format!(
            "insert into {schema}.memories(id, frontmatter, content) \
             select 'g' || lpad(i::text, 4, '0'), jsonb_build_object( \
               'id', 'g' || lpad(i::text, 4, '0'), 'namespace', 'team', 'category', 'fact', \
               'created', '2026-03-01T00:00:00.000Z', 'updated', '2026-03-01T00:00:00.000Z', \
               'source', 'test', 'entityRef', 'svc-' || (i / 20), 'threadId', 't' || (i / 4), \
               'status', case when i % 50 = 0 then 'archived' else 'active' end, \
               'supersededBy', case when i % 7 = 0 then 'g' || lpad((i + 1)::text, 4, '0') end, \
               'links', case when i % 3 = 0 and i > 0 then jsonb_build_array(jsonb_build_object( \
                 'kind', 'supports', 'targetId', 'g' || lpad((i - 1)::text, 4, '0'))) else '[]'::jsonb end), \
               'content ' || i from generate_series(0, 1233) as i"
        ),
    ]);
    for statement in downgrade {
        admin
            .execute(&statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    let store = open_backed(&url, &schema, None).await;
    let (stored, derived) = stored_and_derived(&store).await;
    assert_eq!(stored.len(), 1234);
    assert_eq!(stored, derived);
    let version = admin
        .query_one(&format!("select version from {schema}.schema_version"), &[])
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        version.get::<_, i32>(0),
        bfm_engine::store::schema::CURRENT_VERSION
    );
    ok(store.close().await, "close backfilled");

    admin
        .execute(
            &format!("delete from {schema}.graph_nodes where id >= 'g0600'"),
            &[],
        )
        .await
        .unwrap_or_else(|error| panic!("cut the backfill short: {error}"));
    let store = open_backed(&url, &schema, None).await;
    let (stored, derived) = stored_and_derived(&store).await;
    assert_eq!(stored, derived, "the resumed backfill fills the rest");
    ok(store.close().await, "close resumed");

    let store = open_backed(&url, &schema, None).await;
    let (again, _) = stored_and_derived(&store).await;
    assert_eq!(again, stored, "a complete backfill is left alone");
    ok(store.close().await, "close again");
    drop_schema(&admin, &schema).await;
}

/// The Node suite's third test: a held workflow lock must not block unrelated
/// writes (the shared revision row is only touched at commit time).
#[tokio::test]
async fn a_pending_transaction_does_not_hold_the_global_revision_lock() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let a = open(&url, &schema, None).await;
    let b = open(&url, &schema, None).await;

    ok(
        a.storage()
            .write_memory(write("one", "team", "Shared memory"))
            .await,
        "write",
    );

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
    let state = a.state();
    let storage = a.storage();
    let held = tokio::spawn(async move {
        state
            .with_lock_result("pending/session", || async {
                state.write("pending/session", "held").await?;
                let _ = ready_tx.send(());
                let _ = hold_rx.await;
                storage.record_access("one", "2026-09-21T00:00:00Z").await
            })
            .await
    });
    ready_rx
        .await
        .unwrap_or_else(|error| panic!("the workflow must start: {error}"));

    let storage_b = b.storage();
    let unrelated = storage_b.record_access("one", "2026-09-21T00:00:00Z");
    let completed = tokio::time::timeout(Duration::from_secs(5), unrelated).await;
    assert!(
        completed.is_ok(),
        "an unrelated write must commit while the locked workflow waits"
    );
    ok(
        completed.unwrap_or_else(|_| panic!("timed out")),
        "unrelated access",
    );

    let _ = hold_tx.send(());
    ok(
        held.await.unwrap_or_else(|error| panic!("{error}")),
        "held workflow",
    );
    assert_eq!(access_count(&a, "one").await, 2.0);

    ok(a.close().await, "close a");
    ok(b.close().await, "close b");
    drop_schema(&admin, &schema).await;
}

/// The registry seam: a `PostgresStateStore` bound to a root serves state
/// through the registry functions, including listing and the
/// `PersistenceError` class once the database is gone.
#[tokio::test]
async fn a_bound_postgres_state_store_serves_registry_access() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let store = open_backed(&url, &schema, None).await;
    let dir = bfm_tests::temp_dir("memory-pg-registry-");
    let root = dir.path().join("data");
    let binding = bind_state_store(&root, AnyStateStore::Postgres(store.state()), None);

    let target = root.join("state").join("settings.json");
    assert_eq!(ok(read_state(&target).await, "read absent"), None);
    ok(write_state_file(&target, "{}").await, "write");
    assert_eq!(ok(read_state(&target).await, "read").as_deref(), Some("{}"));
    assert_eq!(
        ok(list_state_files(&root.join("state")).await, "list"),
        ["settings.json".to_owned()]
    );

    // A closed database reaches a registry caller as the database-class
    // error, not as "not found" (the binding stays in place: dropping it would
    // leave the path unbound).
    ok(store.close().await, "close");
    let error = read_state(&target)
        .await
        .err()
        .unwrap_or_else(|| panic!("a closed installation must refuse"));
    assert!(
        error.is_persistence(),
        "the registry must wrap (or pass) the database class: {error}"
    );
    let queue = root.join("state").join("ingest-log.jsonl");
    assert!(
        bfm_engine::store::ledger::read_jsonl_window::<Value>(&queue, 10)
            .await
            .is_err(),
        "a closed database must not read as an empty queue"
    );
    drop(binding);

    drop_schema(&admin, &schema).await;
}

/// Named contract change against Node: the Rust PostgreSQL store has a real
/// `read_tail` (Node has none and reads queues whole), so the shared state
/// scenarios run here unchanged, tail window included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_tail_and_the_shared_state_contract_hold_on_postgres() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let admin = admin_client(&url).await;
    for case in 0..4 {
        let schema = format!("test_{}", unique_suffix());
        let store = open_backed(&url, &schema, None).await;
        let state = store.state();
        match case {
            0 => bfm_tests::conformance::state_reads_a_tail_window(&state).await,
            1 => bfm_tests::conformance::state_documents_and_streams(&state).await,
            2 => bfm_tests::conformance::state_lists_by_prefix(&state).await,
            _ => {
                bfm_tests::conformance::state_with_lock_serializes_read_modify_write(&state).await;
            }
        }
        ok(store.close().await, "close");
        drop_schema(&admin, &schema).await;
    }
}

/// `sslmode` translation through the store surface: the Node default is no
/// TLS, `prefer` always connects (TLS with a plaintext fallback), `require`
/// never falls back to plaintext, and unknown values refuse.
///
/// The verified modes (`verify-ca`/`verify-full`) are exercised for their code
/// path (the rustls provider and the platform trust store load) but their
/// success case cannot be asserted here: neither the CI service nor a local
/// test server presents a certificate a public CA signed. A `require` against
/// a TLS-capable server accepts its self-signed certificate, which is exactly
/// what the Node client's `rejectUnauthorized: false` does.
#[tokio::test]
async fn sslmode_modes_are_the_node_ones() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let separator = if url.contains('?') { '&' } else { '?' };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let ssl_on: bool = admin
        .query_one("select current_setting('ssl')", &[])
        .await
        .map(|row| row.get::<_, String>(0) == "on")
        .unwrap_or(false);

    // No `sslmode` (the environment URL) connects: postgres.js defaults to no
    // TLS, and so does the port.
    let defaulted = open(&url, &schema, None).await;
    ok(defaulted.close().await, "close defaulted");

    let disabled = open(&format!("{url}{separator}sslmode=disable"), &schema, None).await;
    ok(disabled.close().await, "close disabled");

    // `prefer` tries TLS and falls back to plaintext, so it connects whether
    // or not the server speaks TLS.
    let preferred = open(&format!("{url}{separator}sslmode=prefer"), &schema, None).await;
    ok(preferred.close().await, "close preferred");

    // `require` demands TLS. A TLS-capable server (the CI image generates a
    // self-signed certificate) accepts it; a plaintext server must be a
    // failure, never a silent downgrade.
    let required = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=require"),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await;
    if ssl_on {
        let store = required.unwrap_or_else(|error| {
            panic!("sslmode=require must connect to a TLS-capable server: {error}")
        });
        ok(store.close().await, "close required");
    } else {
        assert!(
            required.is_err(),
            "sslmode=require must not connect to a plaintext server"
        );
    }

    // The verified path: construction must not panic, and against these test
    // servers the chain is not publicly trusted, so a failure is expected.
    let _ = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=verify-full"),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await;

    // An unknown sslmode is a refusal, not a guess.
    let unknown = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=wobbly"),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await;
    let refusal = unknown
        .err()
        .unwrap_or_else(|| panic!("wobbly must refuse"));
    assert!(
        refusal.to_string().contains("unsupported sslmode"),
        "{refusal}"
    );

    // An unreachable database fails as a database-class error.
    let unreachable = open_postgres_storage(PostgresOptions {
        url: "postgres://postgres@127.0.0.1:1/bfm_test".to_owned(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await;
    assert!(unreachable.is_err(), "an unreachable database must refuse");

    // An invalid schema name is refused before any connection.
    let error = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some("NotValid".to_owned()),
        cache: None,
        pool_max: None,
    })
    .await
    .err()
    .unwrap_or_else(|| panic!("an invalid schema must be refused"));
    assert_eq!(error.to_string(), "Invalid PostgreSQL schema name");

    drop_schema(&admin, &schema).await;
}

#[tokio::test]
async fn detached_state_writes_commit_before_the_outer_transaction_ends() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let a = open(&url, &schema, None).await;
    let b = open(&url, &schema, None).await;
    let outer = a
        .state()
        .with_lock_result("outer", || async {
            a.state().write("outer", "rolled back").await?;
            bfm_engine::store::postgres::detached(a.state().write("costs/started-at", "committed"))
                .await?;
            bfm_engine::store::postgres::detached(async {
                assert_eq!(
                    b.state().read("costs/started-at").await?.as_deref(),
                    Some("committed")
                );
                assert!(b.state().read("outer").await?.is_none());
                Ok::<(), StoreError>(())
            })
            .await?;
            Err::<(), StoreError>(StoreError::message("rollback"))
        })
        .await;
    assert!(outer.is_err());
    assert_eq!(
        ok(b.state().read("costs/started-at").await, "read committed").as_deref(),
        Some("committed")
    );
    assert!(ok(b.state().read("outer").await, "read rolled back").is_none());
    ok(a.close().await, "close a");
    ok(b.close().await, "close b");
    drop_schema(&admin, &schema).await;
}
