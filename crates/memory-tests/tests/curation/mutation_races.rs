use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_service::governance::{ApplyDeps, apply_actions};
use memory_service::janitor::handlers::version_targets;
use memory_service::janitor::proposals::{derivation_change, governance_change};
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::port::{StorageFactory, StorageLike, StoreError};
use memory_store::registry::{AnyStateStore, bind_state_store, with_state_lock};

async fn access_race<S: StorageLike + 'static>(storage: Arc<S>, data_dir: &Path) {
    storage
        .write_memory(MemoryWrite {
            frontmatter: MemoryFrontmatter::new(
                "race-memory",
                MemoryCategory::Fact,
                "2000-01-01T00:00:00.000Z",
                "2000-01-01T00:00:00.000Z",
                "fixture",
                "team",
            ),
            content: "an old observation".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let before = storage
        .get_memory_by_id("race-memory", Some("team"))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("missing race fixture"));
    let action = version_targets(
        governance_change(
            "race-memory",
            "archived",
            "decayed_unused",
            "old before the concurrent read",
            &|id| (id == "race-memory").then(|| before.clone()),
        ),
        std::slice::from_ref(&before),
    );
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let writer_storage = Arc::clone(&storage);
    let writer_path = data_dir.join("state").join("writer-race");
    let writer = tokio::spawn(async move {
        let ids = vec!["race-memory".to_owned()];
        with_state_lock(&writer_path, || {
            writer_storage.with_memory_locks(&ids, || async {
                writer_storage
                    .get_memory_for_update("race-memory", Some("team"))
                    .await?;
                writer_storage
                    .record_access("race-memory", "2026-10-23T00:00:00.000Z")
                    .await?;
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                Ok::<(), StoreError>(())
            })
        })
        .await
    });
    entered_rx.await.unwrap_or_else(|e| panic!("{e}"));
    let apply_storage = Arc::clone(&storage);
    let apply_dir = data_dir.to_owned();
    let (applying_tx, applying_rx) = tokio::sync::oneshot::channel();
    let mut applying = tokio::spawn(async move {
        let now = || "2026-10-23T00:00:00.000Z".to_owned();
        let _ = applying_tx.send(());
        apply_actions(
            &ApplyDeps {
                storage: &*apply_storage,
                data_dir: &apply_dir,
                now: &now,
            },
            "team",
            &[action],
            "race-apply",
        )
        .await
    });
    applying_rx.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut applying)
            .await
            .is_err(),
        "validation must wait for the source mutation's lock"
    );
    release_tx.send(()).unwrap_or_else(|e| panic!("{e:?}"));
    writer
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|e| panic!("{e}"));
    let result = applying
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        result.applied.is_empty(),
        "a recently read target must not be archived"
    );
    assert_eq!(result.skipped.len(), 1);
    assert_eq!(result.skipped[0].reason, "content_changed");
    assert_eq!(
        storage
            .get_memory_by_id("race-memory", Some("team"))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .and_then(|f| f
                .frontmatter
                .get("lastAccessed")
                .and_then(|v| v.as_str())
                .map(str::to_owned)),
        Some("2026-10-23T00:00:00.000Z".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filesystem_janitor_serializes_validation_with_recent_access() {
    let dir = memory_tests::temp_dir("memory-fs-race-");
    access_race(Arc::new(FS_STORAGE_FACTORY.create(dir.path())), dir.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_janitor_serializes_validation_with_recent_access() {
    let dir = memory_tests::temp_dir("memory-sqlite-race-");
    let store = memory_store::sqlite::open_sqlite(&dir.path().join("race.sqlite"))
        .unwrap_or_else(|e| panic!("{e}"));
    let _binding = bind_state_store(dir.path(), AnyStateStore::Sqlite(store.state()), None, None);
    access_race(Arc::new(store.storage()), dir.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_janitor_locks_fresh_rows_before_validating_targets() {
    let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL race test skipped: MEMORY_TEST_DATABASE_URL is unset");
        return;
    };
    let dir = memory_tests::temp_dir("memory-pg-race-");
    let schema = format!("test_race_{}", std::process::id());
    let store =
        memory_store::postgres::open_postgres_storage(memory_store::postgres::PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let binding = bind_state_store(
        dir.path(),
        AnyStateStore::Postgres(store.state()),
        None,
        None,
    );
    let storage = Arc::new(store.storage());
    access_race(Arc::clone(&storage), dir.path()).await;
    let before = storage
        .get_memory_by_id("race-memory", Some("team"))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("missing rollback fixture"));
    let lookup = |id: &str| (id == "race-memory").then(|| before.clone());
    let archive = governance_change(
        "race-memory",
        "archived",
        "fixture",
        "first mutation succeeds",
        &lookup,
    );
    let mut failing = derivation_change(
        "invalid-id",
        "summary",
        &["race-memory".to_owned()],
        None,
        &lookup,
    );
    failing.memory_id = Some(String::new());
    let now = || "2026-10-23T00:00:00.000Z".to_owned();
    let result = apply_actions(
        &ApplyDeps {
            storage: &*storage,
            data_dir: dir.path(),
            now: &now,
        },
        "team",
        &[archive, failing],
        "failed-apply",
    )
    .await;
    assert!(result.is_err());
    let after = storage
        .get_memory_by_id("race-memory", Some("team"))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("rollback removed original memory"));
    assert_eq!(
        after.frontmatter, before.frontmatter,
        "later action failure must roll back earlier mutation"
    );
    let manifest = memory_service::governance::manifest_path_for(dir.path(), "failed-apply");
    assert!(
        memory_store::registry::read_state(&manifest)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_none(),
        "failed action must not leave an audit manifest that describes committed mutations"
    );
    drop(binding);
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("drop schema {schema} cascade"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}
