//! The PostgreSQL and Redis contract lane. No mocks for the store.
//!
//! The scenarios are `apps/server/src/persistence/postgres.test.ts` and the
//! real-service half of `apps/server/src/persistence/cache.test.ts`,
//! re-expressed against the Rust backend, plus the U5-specific modes: the
//! `sslmode` translations, the migration ladder's version-1 upgrade, and the
//! lock behavior of a pending transaction. Every test talks to the real
//! server named by the environment; nothing here mocks a database.
//!
//! The lane is env-gated exactly as the Node suites are:
//!
//! ```text
//! MEMORY_TEST_DATABASE_URL   postgres://user:password@host:port/db
//! MEMORY_TEST_REDIS_URL      redis://host:port
//! ```
//!
//! CI sets both (`ci.yml`, PostgreSQL 18 + Redis 8);
//! without them each test prints exactly what did not run and returns.
//!
//! Scaffolding connections (creating and dropping test schemas, recreating a
//! version-1 payload) are plaintext, as the Node tests' `postgres(url)` admin
//! handle is; the store's own `sslmode` handling is exercised by
//! `sslmode_modes_are_the_node_ones` through the store surface.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memory_core::graph::build::{GraphFacts, graph_facts};
use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_store::cache::{
    AnyCache, CacheKind, MemoryCache, MemoryCacheOptions, RedisCacheOptions, open_redis_cache,
};
use memory_store::port::{MemoryPatch, StateStore, StorageLike, StoreError};
use memory_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage};
use memory_store::registry::{
    AnyStateStore, bind_state_store, list_state_files, read_state, write_state_file,
};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

fn redis_url() -> Option<String> {
    std::env::var("MEMORY_TEST_REDIS_URL")
        .ok()
        .filter(|url| !url.is_empty())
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
        MemoryCategory::Fact,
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

fn patch(entries: &[(&str, JsonValue)]) -> MemoryPatch {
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

async fn open(url: &str, schema: &str, cache: Option<Arc<AnyCache>>) -> PostgresStore {
    match open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache,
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
        .and_then(JsonValue::as_f64)
        .unwrap_or(0.0)
}

/// The Node suite's first test: durability, isolation, concurrency, rollback,
/// and cache coherence across two stores sharing one cache.
#[tokio::test]
async fn durability_isolation_concurrency_and_cache_coherence() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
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

    // A dedicated revision separates hot projections from journal writes.
    let projection = ok(a.state().projection_revision().await, "projection")
        .unwrap_or_else(|| panic!("the postgres state store answers a projection revision"));
    ok(
        a.state().append("alpha/ingest-journal.jsonl", "{}\n").await,
        "append journal",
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
        "a journal write and a no-op access must not move the projection revision"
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
                    ("tags", JsonValue::Array(vec![JsonValue::from("fresh")])),
                    ("supersededBy", JsonValue::from("other")),
                ]),
                &[],
            )
            .await,
        "patch",
    );
    let patched = ok(a.storage().get_memory_by_id("one", None).await, "get")
        .unwrap_or_else(|| panic!("one must exist"));
    assert_eq!(
        patched
            .frontmatter
            .get("tags")
            .and_then(JsonValue::as_array),
        Some([JsonValue::from("fresh")].as_slice())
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
            state.append("journal/log", &format!("{index}\n")).await
        }));
    }
    for append in appends {
        ok(
            append.await.unwrap_or_else(|error| panic!("{error}")),
            "concurrent append",
        );
    }
    let journal = ok(b.state().read("journal/log").await, "read journal")
        .unwrap_or_else(|| panic!("the journal must exist"));
    assert_eq!(journal.trim().lines().count(), 10);
    ok(
        a.state().write("journal/log", "reset\n").await,
        "reset journal",
    );
    ok(
        b.state().append("journal/log", "next\n").await,
        "append next",
    );
    assert_eq!(
        ok(a.state().read("journal/log").await, "read journal").as_deref(),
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
        ok(a.state().list("journal/").await, "list"),
        ["journal/log".to_owned()]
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
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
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
        }),
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: Some(Arc::clone(&cache)),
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
    for statement in [
        format!(
            "alter table {schema}.documents alter column body type text using convert_from(body, 'UTF8')"
        ),
        format!(
            "alter table {schema}.stream_entries alter column body type text using convert_from(body, 'UTF8')"
        ),
        format!("drop table {schema}.entity_relations"),
        format!("drop table {schema}.graph_edges"),
        format!("drop table {schema}.graph_nodes"),
        format!("alter table {schema}.schema_version drop column projection_revision"),
        format!("alter table {schema}.memories drop column version"),
        format!("update {schema}.schema_version set version = 1"),
    ] {
        admin
            .execute(&statement, &[])
            .await
            .unwrap_or_else(|error| panic!("downgrade to version 1: {error}"));
    }
    let upgraded = open(&url, &schema, None).await;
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
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    ok(open(&url, &schema, None).await.close().await, "close fresh");
    for statement in [
        format!("drop table {schema}.entity_relations"),
        format!("drop table {schema}.graph_edges"),
        format!("drop table {schema}.graph_nodes"),
        format!("update {schema}.schema_version set version = 3"),
        format!(
            "insert into {schema}.memories(id, namespace, frontmatter, content) \
             select 'g' || lpad(i::text, 4, '0'), 'team', jsonb_build_object( \
               'id', 'g' || lpad(i::text, 4, '0'), 'namespace', 'team', 'category', 'fact', \
               'created', '2026-03-01T00:00:00.000Z', 'updated', '2026-03-01T00:00:00.000Z', \
               'source', 'test', 'entityRef', 'svc-' || (i / 20), 'threadId', 't' || (i / 4), \
               'status', case when i % 50 = 0 then 'archived' else 'active' end, \
               'supersededBy', case when i % 7 = 0 then 'g' || lpad((i + 1)::text, 4, '0') end, \
               'links', case when i % 3 = 0 and i > 0 then jsonb_build_array(jsonb_build_object( \
                 'kind', 'supports', 'targetId', 'g' || lpad((i - 1)::text, 4, '0'))) else '[]'::jsonb end), \
               'content ' || i from generate_series(0, 1233) as i"
        ),
    ] {
        admin
            .execute(&statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    let store = open(&url, &schema, None).await;
    let (stored, derived) = stored_and_derived(&store).await;
    assert_eq!(stored.len(), 1234);
    assert_eq!(stored, derived);
    let version = admin
        .query_one(&format!("select version from {schema}.schema_version"), &[])
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        version.get::<_, i32>(0),
        memory_store::schema::CURRENT_VERSION
    );
    ok(store.close().await, "close backfilled");

    admin
        .execute(
            &format!("delete from {schema}.graph_nodes where id >= 'g0600'"),
            &[],
        )
        .await
        .unwrap_or_else(|error| panic!("cut the backfill short: {error}"));
    let store = open(&url, &schema, None).await;
    let (stored, derived) = stored_and_derived(&store).await;
    assert_eq!(stored, derived, "the resumed backfill fills the rest");
    ok(store.close().await, "close resumed");

    let store = open(&url, &schema, None).await;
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
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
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
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let state = a.state();
    let storage = a.storage();
    let held = tokio::spawn(async move {
        state
            .with_lock_result("pending/session", || async {
                state.write("pending/session", "held").await?;
                let _ = ready_tx.send(());
                let _ = gate_rx.await;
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

    let _ = gate_tx.send(());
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
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let store = open(&url, &schema, None).await;
    let dir = memory_tests::temp_dir("memory-pg-registry-");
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
    // fall back to an auto-created filesystem store at the same path).
    ok(store.close().await, "close");
    let error = read_state(&target)
        .await
        .err()
        .unwrap_or_else(|| panic!("a closed installation must refuse"));
    assert!(
        error.is_persistence(),
        "the registry must wrap (or pass) the database class: {error}"
    );
    let journal = root.join("state").join("ingest-journal.jsonl");
    assert!(
        memory_store::ledger::read_jsonl_window::<JsonValue>(&journal, 10)
            .await
            .is_err(),
        "a closed database must not read as an empty journal"
    );
    drop(binding);

    drop_schema(&admin, &schema).await;
}

/// Named contract change against Node: the Rust PostgreSQL store has a real
/// `read_tail` (Node has none and reads journals whole), so the shared state
/// scenarios run here unchanged, tail window included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_tail_and_the_shared_state_contract_hold_on_postgres() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let admin = admin_client(&url).await;
    for case in 0..4 {
        let schema = format!("test_{}", unique_suffix());
        let store = open(&url, &schema, None).await;
        let state = store.state();
        match case {
            0 => memory_tests::conformance::state_reads_a_tail_window(&state).await,
            1 => memory_tests::conformance::state_documents_and_streams(&state).await,
            2 => memory_tests::conformance::state_lists_by_prefix(&state).await,
            _ => {
                memory_tests::conformance::state_with_lock_serializes_read_modify_write(&state)
                    .await;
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
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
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
    })
    .await;

    // An unknown sslmode is a refusal, not a guess.
    let unknown = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=wobbly"),
        schema: Some(schema.clone()),
        cache: None,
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
        url: "postgres://postgres@127.0.0.1:1/memory_test".to_owned(),
        schema: Some(schema.clone()),
        cache: None,
    })
    .await;
    assert!(unreachable.is_err(), "an unreachable database must refuse");

    // An invalid schema name is refused before any connection.
    let error = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some("NotValid".to_owned()),
        cache: None,
    })
    .await
    .err()
    .unwrap_or_else(|| panic!("an invalid schema must be refused"));
    assert_eq!(error.to_string(), "Invalid PostgreSQL schema name");

    drop_schema(&admin, &schema).await;
}

/// The Redis arm against a real server: prefix isolation, TTL, oversize reads
/// and writes, and deletion.
#[tokio::test]
async fn the_redis_cache_round_trips_with_ttl_and_bounds() {
    let Some(url) = redis_url() else {
        eprintln!("note: Redis lane skipped (set MEMORY_TEST_REDIS_URL)");
        return;
    };
    let prefix = format!("memory-test:{}:", unique_suffix());
    let cache = open_redis_cache(RedisCacheOptions {
        url: Some(url.clone()),
        prefix: prefix.clone(),
        timeout_ms: Some(1000),
        ..Default::default()
    })
    .await;
    assert_eq!(
        cache.kind(),
        CacheKind::Redis,
        "a reachable Redis must be used, not silently skipped"
    );

    cache.set("plain", "value").await;
    assert_eq!(cache.get("plain").await, Some("value".to_owned()));
    cache.delete("plain").await;
    assert_eq!(cache.get("plain").await, None);

    // A short TTL expires without a read extending it.
    let expiring = open_redis_cache(RedisCacheOptions {
        url: Some(url.clone()),
        prefix: prefix.clone(),
        ttl_ms: Some(50),
        timeout_ms: Some(1000),
        ..Default::default()
    })
    .await;
    expiring.set("ttl", "short").await;
    assert_eq!(expiring.get("ttl").await, Some("short".to_owned()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(expiring.get("ttl").await, None, "the TTL must expire");

    // Oversize values: a write over the budget deletes instead of storing, and
    // a read over the budget is rejected without downloading it.
    let bounded = open_redis_cache(RedisCacheOptions {
        url: Some(url.clone()),
        prefix: prefix.clone(),
        max_value_bytes: Some(8),
        timeout_ms: Some(1000),
        ..Default::default()
    })
    .await;
    bounded.set("bounded", "12345678").await;
    assert_eq!(bounded.get("bounded").await, Some("12345678".to_owned()));
    bounded.set("bounded", "123456789").await;
    assert_eq!(
        bounded.get("bounded").await,
        None,
        "an oversize replacement must not leave the old value standing"
    );

    // A different prefix never sees the other's keys.
    let other_prefix = open_redis_cache(RedisCacheOptions {
        url: Some(url.clone()),
        prefix: format!("memory-test:other:{}:", unique_suffix()),
        timeout_ms: Some(1000),
        ..Default::default()
    })
    .await;
    cache.set("shared", "mine").await;
    assert_eq!(other_prefix.get("shared").await, None);
    cache.set("isolated", "mine").await;
    assert_eq!(other_prefix.get("isolated").await, None);

    cache.close().await;
    expiring.close().await;
    bounded.close().await;
    other_prefix.close().await;
    assert_eq!(
        cache.get("isolated").await,
        None,
        "closed caches answer none"
    );
}

/// A Redis that stops answering degrades: the first timed-out command closes
/// the connection, every later operation answers "no value", and the caller
/// never sees an error. The socket is a real listener that never speaks RESP —
/// no mock client.
#[tokio::test]
async fn a_redis_that_never_answers_degrades_to_uncached_reads() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let address = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("{error}"));
    tokio::spawn(async move {
        // Accept and hold: an open connection that never answers a command.
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });

    let started = std::time::Instant::now();
    let cache = open_redis_cache(RedisCacheOptions {
        url: Some(format!("redis://{address}/")),
        prefix: "memory-test:".to_owned(),
        timeout_ms: Some(100),
        ..Default::default()
    })
    .await;
    cache.set("a", "value").await;
    assert_eq!(cache.get("a").await, None, "a timeout answers no value");
    assert_eq!(cache.get("a").await, None, "and stays closed afterwards");
    cache.delete("a").await;
    cache.close().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the operations must be deadline-bounded, took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn detached_state_writes_commit_before_the_outer_transaction_ends() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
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
            memory_store::postgres::detached(a.state().write("costs/started-at", "committed"))
                .await?;
            memory_store::postgres::detached(async {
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

/// A schema the removed janitor ran against carries its dirty trigger (under
/// both names), the queue tables and the entity indexes; the next open drops
/// all of them and writes still land.
#[tokio::test]
async fn a_schema_left_by_the_janitor_is_cleaned_on_open() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    ok(open(&url, &schema, None).await.close().await, "close seed");

    let mut seed = String::new();
    for name in ["memory", "nevermem"] {
        seed.push_str(&format!(
            "create function {schema}.{name}_enqueue_dirty() returns trigger language plpgsql
                as $$ begin insert into {schema}.janitor_jobs values (NEW.id); return NEW; end $$;
             create trigger {name}_dirty after insert or update on {schema}.memories
                for each row execute function {schema}.{name}_enqueue_dirty();"
        ));
    }
    admin
        .batch_execute(&format!(
            "create table {schema}.janitor_jobs (id text);
             create table {schema}.janitor_watermarks (namespace text primary key);
             create index memories_entity_normalized on {schema}.memories (namespace, id);
             create index memories_supersession_bucket on {schema}.memories (id);
             {seed}"
        ))
        .await
        .unwrap_or_else(|error| panic!("seed the janitor schema: {error}"));

    let store = open(&url, &schema, None).await;
    let leftovers: Vec<String> = admin
        .query(
            "select t.tgname::text from pg_trigger t join pg_class c on c.oid = t.tgrelid
             join pg_namespace n on n.oid = c.relnamespace
             where n.nspname = $1 and c.relname = 'memories' and not t.tgisinternal
             union all
             select p.proname::text from pg_proc p join pg_namespace n on n.oid = p.pronamespace
             where n.nspname = $1 and p.proname like '%enqueue_dirty'
             union all
             select c.relname::text from pg_class c join pg_namespace n on n.oid = c.relnamespace
             where n.nspname = $1 and (c.relname like 'janitor_%'
                or c.relname in ('memories_entity_normalized', 'memories_supersession_bucket'))
             order by 1",
            &[&schema],
        )
        .await
        .unwrap_or_else(|error| panic!("list leftovers: {error}"))
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");

    ok(
        store
            .storage()
            .write_memory(write("one", "alpha", "x"))
            .await,
        "write",
    );
    assert!(
        ok(
            store.storage().get_memory_by_id("one", Some("alpha")).await,
            "read"
        )
        .is_some(),
        "the write must land"
    );

    ok(store.close().await, "close");
    drop_schema(&admin, &schema).await;
}
