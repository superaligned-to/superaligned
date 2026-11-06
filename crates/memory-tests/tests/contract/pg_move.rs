//! The PostgreSQL `move_memory` lane.
//!
//! Gated on `MEMORY_TEST_DATABASE_URL`; without it every test returns early
//! with a note, as the other PostgreSQL lanes do. Mirrors
//! `moveMemory` in `apps/server/src/persistence/postgres.ts`: one row-locked
//! transaction that retargets the namespace, refuses an identity mismatch, a
//! missing row and a record that changed since it was read, and treats an
//! already-moved record as done.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_store::port::{MemoryPatch, StorageLike, StoreError};
use memory_store::postgres::{PostgresOptions, PostgresStore, open_postgres_storage};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{:x}{:x}", nanos, COUNTER.fetch_add(1, Ordering::SeqCst))
}

async fn admin_client(url: &str) -> Client {
    let mut config: Config = url
        .parse()
        .unwrap_or_else(|err| panic!("the test DSN does not parse: {err}"));
    config.ssl_mode(SslMode::Disable);
    let (client, connection) = config
        .connect(NoTls)
        .await
        .unwrap_or_else(|err| panic!("the admin connection failed: {err}"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

fn ok<T>(res: Result<T, StoreError>, what: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{what}: {err}"),
    }
}

fn refusal<T>(res: Result<T, StoreError>, what: &str) -> String {
    match res {
        Ok(_) => panic!("{what}: expected a refusal"),
        Err(err) => err.to_string(),
    }
}

fn write(id: &str, namespace: &str, content: &str) -> MemoryWrite {
    MemoryWrite {
        frontmatter: MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-09-20T00:00:00Z",
            "2026-09-20T00:00:00Z",
            "test",
            namespace,
        ),
        content: content.to_owned(),
    }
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

#[tokio::test]
async fn move_memory_retargets_the_namespace_in_one_transaction() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let locator = ok(
        storage
            .write_memory(write("mem-1", "source-space", " body "))
            .await,
        "write",
    );
    let src = ok(storage.read_memory_by_locator(&locator).await, "read")
        .unwrap_or_else(|| panic!("the record must exist"));

    let mut target_write = write("mem-1", "destination-space", &src.content);
    target_write
        .frontmatter
        .set("updated", "2026-09-21T00:00:00Z");
    let moved = ok(
        storage.move_memory(&src, target_write.clone()).await,
        "move",
    )
    .unwrap_or_else(|| panic!("postgres supports move_memory"));
    assert_eq!(moved.locator, src.locator);
    assert_eq!(moved.frontmatter, target_write.frontmatter);
    assert_eq!(moved.content, "body");

    let read = ok(storage.get_memory_by_id("mem-1", None).await, "get")
        .unwrap_or_else(|| panic!("the record must exist"));
    assert_eq!(
        read.frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str),
        Some("destination-space")
    );
    assert!(
        ok(
            storage.read_all_memories(Some("source-space")).await,
            "source-space"
        )
        .is_empty(),
        "nothing stays behind"
    );
    assert_eq!(
        ok(
            storage.read_all_memories(Some("destination-space")).await,
            "destination-space"
        )
        .len(),
        1
    );

    let again = ok(
        storage.move_memory(&src, target_write.clone()).await,
        "repeat",
    )
    .unwrap_or_else(|| panic!("postgres supports move_memory"));
    assert_eq!(again.frontmatter, target_write.frontmatter);

    let _ = admin
        .execute(&format!("drop schema if exists {schema} cascade"), &[])
        .await;
}

#[tokio::test]
async fn move_memory_refuses_identity_drift_and_changed_records() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!("test_{}", unique_suffix());
    let admin = admin_client(&url).await;
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let locator = ok(
        storage
            .write_memory(write("mem-2", "source-space", "text"))
            .await,
        "write",
    );
    let src = ok(storage.read_memory_by_locator(&locator).await, "read")
        .unwrap_or_else(|| panic!("the record must exist"));

    assert_eq!(
        refusal(
            storage
                .move_memory(&src, write("mem-other", "destination-space", "text"))
                .await,
            "identity"
        ),
        "Invalid memory move identity"
    );
    let mut nameless = write("mem-2", "destination-space", "text");
    nameless.frontmatter.set("namespace", "");
    assert_eq!(
        refusal(storage.move_memory(&src, nameless).await, "namespace"),
        "Invalid memory move identity"
    );

    let mut patch = MemoryPatch::new();
    patch.set("confidence", 0.5);
    patch.set("updated", "2026-09-22T00:00:00Z");
    ok(storage.update_memory("mem-2", &patch, &[]).await, "update");
    let changed = refusal(
        storage
            .move_memory(&src, write("mem-2", "destination-space", "text"))
            .await,
        "changed",
    );
    assert!(changed.contains("changed"), "{changed}");

    ok(storage.remove_memory_file(&locator).await, "remove");
    assert_eq!(
        refusal(
            storage
                .move_memory(&src, write("mem-2", "destination-space", "text"))
                .await,
            "gone"
        ),
        "Memory no longer exists"
    );

    let _ = admin
        .execute(&format!("drop schema if exists {schema} cascade"), &[])
        .await;
}
