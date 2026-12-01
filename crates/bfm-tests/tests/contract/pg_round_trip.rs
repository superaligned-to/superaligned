//! The PostgreSQL contract lane. No mocks for the store.
//!
//! The scenarios cover the store contract against the Rust backend, plus the
//! `sslmode` translations, the migration lock, and the lock behavior of a
//! pending transaction. Every test talks to the real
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

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use bfm_engine::store::port::{MemoryPatch, StorageLike, StoreError};
use bfm_engine::store::postgres::{
    PostgresOptions, PostgresStorage, PostgresStore, detached, open_postgres_storage,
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

async fn get(st: &PostgresStorage, key: &str) -> Option<String> {
    ok(st.idem_get(key).await, "idempotency read")
}

async fn open(url: &str, schema: &str) -> PostgresStore {
    match open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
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

/// Durability, isolation, concurrency and rollback across two stores on one
/// schema.
#[tokio::test]
async fn durability_isolation_concurrency_and_rollback() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let a = open(&url, &schema).await;
    let b = open(&url, &schema).await;

    let _ = ok(
        a.storage()
            .write_memory(write("one", "alpha", " Example "))
            .await,
        "write",
    );

    let projection = ok(a.storage().memory_revision().await, "projection");
    ok(
        a.storage()
            .record_access("absent", "2026-09-21T00:00:00Z")
            .await,
        "access on an unknown id",
    );
    assert_eq!(
        ok(a.storage().memory_revision().await, "projection"),
        projection,
        "a no-op access must not move the projection revision"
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
    assert_eq!(access_count(&b, "one").await, 20.0);
    assert_eq!(
        ok(a.storage().memory_revision().await, "projection"),
        projection,
        "access bumps are not projection moves"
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
    let cleared = ok(a.storage().get_memory_by_id("one", None).await, "get")
        .unwrap_or_else(|| panic!("one must exist"));
    assert_eq!(cleared.frontmatter.superseded_by(), None);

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

    // Rollback: failed locked work leaves no writes.
    let (sa, sb) = (a.storage(), b.storage());
    ok(sa.idem_put("settings", "base").await, "put");
    let rolled = sa
        .with_lock(
            "settings",
            Box::pin(async {
                sa.idem_put("settings", "bad").await?;
                Err::<(), StoreError>(StoreError::message("rollback"))
            }),
        )
        .await;
    assert!(rolled.is_err(), "the work's error must surface");
    assert_eq!(get(&sb, "settings").await.as_deref(), Some("base"));

    // A panic inside locked work rolls back too, and the store stays usable
    // (the panicked transaction's connection is retired).
    let st = a.storage();
    let panicked = tokio::spawn(async move {
        st.with_lock(
            "settings",
            Box::pin(async {
                st.idem_put("settings", "worse")
                    .await
                    .unwrap_or_else(|error| panic!("write: {error}"));
                if std::hint::black_box(true) {
                    panic!("rollback");
                }
                Ok(())
            }),
        )
        .await
    });
    assert!(panicked.await.is_err(), "the panic must propagate");
    assert_eq!(
        get(&sb, "settings").await.as_deref(),
        Some("base"),
        "a panicked transaction must not commit"
    );

    // The advisory lock serializes a read/modify/write across both stores.
    ok(sa.idem_put("counter", "0").await, "counter");
    let mut increments = Vec::new();
    for index in 0..10 {
        let st = if index % 2 == 0 {
            a.storage()
        } else {
            b.storage()
        };
        increments.push(tokio::spawn(async move {
            st.with_lock(
                "counter",
                Box::pin(async {
                    let cur = st
                        .idem_get("counter")
                        .await?
                        .unwrap_or_else(|| "0".to_owned());
                    let next = cur.parse::<i64>().unwrap_or(0) + 1;
                    st.idem_put("counter", &next.to_string()).await
                }),
            )
            .await
        }));
    }
    for increment in increments {
        ok(
            increment.await.unwrap_or_else(|error| panic!("{error}")),
            "increment",
        );
    }
    assert_eq!(get(&sb, "counter").await.as_deref(), Some("10"));

    // Close and reopen: durable rows and the counters.
    ok(a.close().await, "close a");
    let reopened = open(&url, &schema).await;
    assert_eq!(
        get(&reopened.storage(), "counter").await.as_deref(),
        Some("10")
    );
    assert_eq!(access_count(&reopened, "one").await, 20.0);

    // Removal, then the final state.
    assert!(ok(b.storage().erase_node("one").await, "erase"));
    assert_eq!(
        ok(b.storage().get_memory_by_id("one", None).await, "get"),
        None
    );

    ok(b.close().await, "close b");
    ok(reopened.close().await, "close reopened");
    drop_schema(&admin, &schema).await;
}

/// The Node suite's second test: migration serialization, version isolation,
/// cached installations, reopening, and the newer-version refusal.
#[tokio::test]
async fn migrations_serialize_reject_future_versions_and_isolate_installations() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let other_schema = format!("{schema}_b");
    let admin = admin_client(&url).await;
    // Two concurrent starts on one empty schema serialize on the advisory
    // lock; both succeed.
    let (first, second) = tokio::join!(
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            pool_max: None,
        }),
        open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            pool_max: None,
        }),
    );
    let a = first.unwrap_or_else(|error| panic!("first open: {error}"));
    let b = second.unwrap_or_else(|error| panic!("second open: {error}"));
    let other = open(&url, &other_schema).await;

    // Identical ids in two installations stay isolated.
    ok(
        a.storage()
            .write_memory(write("same-id", "isolated", "installation A"))
            .await,
        "write a",
    );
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
    assert_ne!(
        a.identity(),
        other.identity(),
        "each installation has its own identity"
    );

    // Nested with_lock joins the outer transaction instead of deadlocking.
    let sa = a.storage();
    ok(
        sa.with_lock(
            "nested",
            Box::pin(async {
                sa.with_lock("nested", Box::pin(sa.idem_put("nested", "safe")))
                    .await
            }),
        )
        .await,
        "nested lock",
    );
    assert_eq!(get(&b.storage(), "nested").await.as_deref(), Some("safe"));

    ok(a.close().await, "close a");
    assert!(
        a.storage().get_memory_by_id("same-id", None).await.is_err(),
        "a closed installation must fail reads"
    );

    let reopened = open(&url, &schema).await;
    assert_eq!(
        get(&reopened.storage(), "nested").await.as_deref(),
        Some("safe")
    );
    assert_eq!(
        ok(
            reopened.storage().get_memory_by_id("same-id", None).await,
            "read after reopen"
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
    ok(reopened.close().await, "close reopened");
    drop_schema(&admin, &schema).await;
    drop_schema(&admin, &other_schema).await;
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
    let a = open(&url, &schema).await;
    let b = open(&url, &schema).await;

    ok(
        a.storage()
            .write_memory(write("one", "team", "Shared memory"))
            .await,
        "write",
    );

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
    let storage = a.storage();
    let held = tokio::spawn(async move {
        storage
            .with_lock(
                "pending/session",
                Box::pin(async {
                    storage.idem_put("pending/session", "held").await?;
                    let _ = ready_tx.send(());
                    let _ = hold_rx.await;
                    storage.record_access("one", "2026-09-21T00:00:00Z").await
                }),
            )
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
    let defaulted = open(&url, &schema).await;
    ok(defaulted.close().await, "close defaulted");

    let disabled = open(&format!("{url}{separator}sslmode=disable"), &schema).await;
    ok(disabled.close().await, "close disabled");

    // `prefer` tries TLS and falls back to plaintext, so it connects whether
    // or not the server speaks TLS.
    let preferred = open(&format!("{url}{separator}sslmode=prefer"), &schema).await;
    ok(preferred.close().await, "close preferred");

    // `require` demands TLS. A TLS-capable server (the CI image generates a
    // self-signed certificate) accepts it; a plaintext server must be a
    // failure, never a silent downgrade.
    let required = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=require"),
        schema: Some(schema.clone()),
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
        pool_max: None,
    })
    .await;

    // An unknown sslmode is a refusal, not a guess.
    let unknown = open_postgres_storage(PostgresOptions {
        url: format!("{url}{separator}sslmode=wobbly"),
        schema: Some(schema.clone()),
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
        pool_max: None,
    })
    .await;
    assert!(unreachable.is_err(), "an unreachable database must refuse");

    // An invalid schema name is refused before any connection.
    let error = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some("NotValid".to_owned()),
        pool_max: None,
    })
    .await
    .err()
    .unwrap_or_else(|| panic!("an invalid schema must be refused"));
    assert_eq!(error.to_string(), "Invalid PostgreSQL schema name");

    drop_schema(&admin, &schema).await;
}

#[tokio::test]
async fn detached_writes_commit_before_the_outer_transaction_ends() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let a = open(&url, &schema).await;
    let b = open(&url, &schema).await;
    let (sa, sb) = (a.storage(), b.storage());
    let outer = sa
        .with_lock(
            "outer",
            Box::pin(async {
                sa.idem_put("outer", "rolled back").await?;
                detached(sa.idem_put("started-at", "committed")).await?;
                detached(async {
                    assert_eq!(
                        sb.idem_get("started-at").await?.as_deref(),
                        Some("committed")
                    );
                    assert!(sb.idem_get("outer").await?.is_none());
                    Ok::<(), StoreError>(())
                })
                .await?;
                Err::<(), StoreError>(StoreError::message("rollback"))
            }),
        )
        .await;
    assert!(outer.is_err());
    assert_eq!(get(&sb, "started-at").await.as_deref(), Some("committed"));
    assert!(get(&sb, "outer").await.is_none());
    ok(a.close().await, "close a");
    ok(b.close().await, "close b");
    drop_schema(&admin, &schema).await;
}
