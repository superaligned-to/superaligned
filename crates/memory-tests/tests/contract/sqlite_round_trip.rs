//! The SQLite contract lane: the shared conformance scenarios
//! (`memory_tests::conformance`) against `SqliteStorageFactory` and the
//! SQLite state store, plus what is SQLite's own.

use memory_store::port::{StateStore, StorageFactory, StorageLike};
use memory_store::sqlite::{DEFAULT_FILE, SqliteStateStore, SqliteStorageFactory, open_sqlite};
use memory_store::vectors::AnyVectorStore;
use memory_tests::conformance::{self, ok, write};
use memory_tests::temp_dir;

const F: SqliteStorageFactory = SqliteStorageFactory;

macro_rules! storage_case {
    ($name:ident) => {
        #[tokio::test]
        async fn $name() {
            let dir = temp_dir("memory-sqlite-lane-");
            conformance::$name(&F, dir.path()).await;
        }
    };
    ($name:ident, multi) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            let dir = temp_dir("memory-sqlite-lane-");
            conformance::$name(&F, dir.path()).await;
        }
    };
}

storage_case!(a_written_memory_reads_back);
storage_case!(a_written_memory_is_retrievable_by_id);
storage_case!(structured_attributes_round_trip);
storage_case!(both_validity_bounds_survive);
storage_case!(an_unknown_id_reads_as_none);
storage_case!(read_all_returns_every_memory_once);
storage_case!(update_patches_frontmatter_only);
storage_case!(reads_are_scoped_by_namespace);
storage_case!(remove_drops_the_record);
storage_case!(a_locator_round_trips);
storage_case!(a_previous_instance_writes_are_read);
storage_case!(updating_an_unknown_id_creates_nothing);
storage_case!(record_recurrence_counts_and_leaves_the_rest);
storage_case!(
    parallel_recurrence_across_instances_counts_every_bump,
    multi
);
storage_case!(a_bump_and_a_patch_serialize, multi);
storage_case!(recurrence_on_an_unknown_id_is_a_no_op);
storage_case!(clear_removes_fields);
storage_case!(concurrent_patches_to_one_id_all_land, multi);

#[tokio::test]
async fn two_roots_are_isolated() {
    let a = temp_dir("memory-sqlite-lane-a-");
    let b = temp_dir("memory-sqlite-lane-b-");
    conformance::two_roots_are_isolated(&F, a.path(), b.path()).await;
}

fn state(dir: &std::path::Path) -> SqliteStateStore {
    ok(open_sqlite(&dir.join(DEFAULT_FILE)), "open").state()
}

#[tokio::test]
async fn state_documents_and_streams() {
    let dir = temp_dir("memory-sqlite-lane-");
    conformance::state_documents_and_streams(&state(dir.path())).await;
}

#[tokio::test]
async fn state_lists_by_prefix() {
    let dir = temp_dir("memory-sqlite-lane-");
    conformance::state_lists_by_prefix(&state(dir.path())).await;
}

#[tokio::test]
async fn state_reads_a_tail_window() {
    let dir = temp_dir("memory-sqlite-lane-");
    conformance::state_reads_a_tail_window(&state(dir.path())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_with_lock_serializes_read_modify_write() {
    let dir = temp_dir("memory-sqlite-lane-");
    conformance::state_with_lock_serializes_read_modify_write(&state(dir.path())).await;
}

#[tokio::test]
async fn vectors_upsert_search_and_forget_by_space() {
    let dir = temp_dir("memory-sqlite-lane-");
    let store = ok(open_sqlite(&dir.path().join(DEFAULT_FILE)), "open");
    let vecs = AnyVectorStore::Sqlite(store.vectors());
    let rev = ok(store.state().revision().await, "revision");
    conformance::vectors_upsert_search_and_forget_by_space(&vecs).await;
    assert_ne!(ok(store.state().revision().await, "revision"), rev);
}

#[tokio::test]
async fn everything_lives_in_one_file_and_a_second_connection_sees_it() {
    let dir = temp_dir("memory-sqlite-lane-");
    let s = F.create(dir.path());
    ok(s.write_memory(write("mem-1")).await, "write");
    ok(
        state(dir.path())
            .append("team/recall-journal.jsonl", "{}\n")
            .await,
        "append",
    );
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap_or_else(|err| panic!("{err}"))
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
        .collect();
    names.sort();
    assert_eq!(names, [DEFAULT_FILE]);
    let other = state(dir.path());
    assert_eq!(
        ok(other.read("team/recall-journal.jsonl").await, "read"),
        Some("{}\n".to_owned())
    );
    let file = ok(
        F.create(dir.path()).get_memory_by_id("mem-1", None).await,
        "get",
    )
    .unwrap_or_else(|| panic!("the record must exist"));
    assert!(file.locator.starts_with("sqlite:"), "{}", file.locator);
}

#[tokio::test]
async fn sqlite_generated_stats_migrate_to_filesystem_byte_for_byte() {
    use memory_cli::commands::migrate_store::side::Side;
    use memory_cli::commands::migrate_store::units::{Opts, copy, preflight};
    use memory_cli::commands::migrate_store::verify::{compare, digest};

    let dir = temp_dir("memory-sqlite-stats-migration-");
    let file = dir.path().join(DEFAULT_FILE);
    let stats_key = "stats/default/memories.json";
    {
        let store = ok(open_sqlite(&file), "open");
        let storage = store.storage();
        ok(storage.write_memory(write("mem-1")).await, "write");
        ok(
            storage.rebuild_stats("default", 1_800_000_000_000.0).await,
            "rebuild",
        );
        let stats = ok(storage.read_stats("default").await, "read stats")
            .unwrap_or_else(|| panic!("rebuilt stats must exist"));
        ok(storage.write_stats("default", &stats).await, "write stats");
        ok(
            storage
                .record_access("mem-1", "2026-11-06T00:00:00.000Z")
                .await,
            "record access",
        );
    }
    let source = Side::sqlite(&file).unwrap_or_else(|err| panic!("reopen source: {err}"));
    let before = source
        .read(stats_key)
        .await
        .unwrap_or_else(|err| panic!("read generated stats: {err}"))
        .unwrap_or_else(|| panic!("generated stats must exist"));
    let expected = digest(&source)
        .await
        .unwrap_or_else(|err| panic!("source digest: {err}"));
    let target_dir = dir.path().join("migrated");
    let target = Side::filesystem(&target_dir, &dir.path().join("tokens.json"));
    preflight(&source, &target, false)
        .await
        .unwrap_or_else(|err| panic!("preflight: {err}"));
    copy(&source, &target, Opts::default())
        .await
        .unwrap_or_else(|err| panic!("copy: {err}"));
    assert_eq!(
        std::fs::read(target_dir.join(stats_key))
            .unwrap_or_else(|err| panic!("copied stats: {err}")),
        before.as_bytes(),
    );
    assert_eq!(
        compare(
            &expected,
            &digest(&target)
                .await
                .unwrap_or_else(|err| panic!("target digest: {err}")),
        ),
        None,
    );
}
