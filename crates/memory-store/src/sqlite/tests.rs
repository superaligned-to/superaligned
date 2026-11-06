use super::*;
use crate::port::{StateStore, StorageLike};
use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};

fn open(dir: &Path) -> SqliteStore {
    open_sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"))
}

#[test]
fn sqlite_urls_name_a_file() {
    for (url, path) in [
        (
            "sqlite:///Users/me/.memory/data/memory.sqlite3",
            "/Users/me/.memory/data/memory.sqlite3",
        ),
        ("sqlite:/tmp/a%20b.sqlite3", "/tmp/a b.sqlite3"),
        ("sqlite:rel/x.db?mode=rwc", "rel/x.db"),
    ] {
        assert_eq!(sqlite_path_of(url).ok(), Some(PathBuf::from(path)), "{url}");
    }
    for bad in ["postgres://h/db", "sqlite:", "sqlite://"] {
        assert!(sqlite_path_of(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn a_reopened_file_keeps_its_identity_and_refuses_a_newer_schema() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-");
    let first = open(dir.path()).identity().to_owned();
    assert_eq!(open(dir.path()).identity(), first);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.path().join(DEFAULT_FILE))
            .unwrap_or_else(|err| panic!("{err}"))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let conn =
        Connection::open(dir.path().join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"));
    conn.execute("update schema_version set version = 2", [])
        .unwrap_or_else(|err| panic!("{err}"));
    drop(conn);
    let err = open_sqlite(&dir.path().join(DEFAULT_FILE))
        .err()
        .unwrap_or_else(|| panic!("a newer schema must be refused"));
    assert_eq!(
        err.to_string(),
        "Unsupported SQLite storage schema version: 2"
    );
}

#[tokio::test]
async fn counters_bump_in_sql_and_move_only_the_plain_revision() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-");
    let store = open(dir.path());
    let storage = store.storage();
    let mut fm = MemoryFrontmatter::new(
        "mem-1",
        MemoryCategory::Fact,
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "test",
        "default",
    );
    fm.set("accessCount", 3.0);
    storage
        .write_memory(MemoryWrite {
            frontmatter: fm,
            content: "  body  ".to_owned(),
        })
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let proj = storage.memory_revision().await.ok().flatten();
    let rev = store.state().revision().await.ok();
    storage
        .record_access("mem-1", "2026-03-02T00:00:00.000Z")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    storage
        .record_access("mem-1", "2026-03-01T12:00:00.000Z")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let got = storage
        .get_memory_by_id("mem-1", Some("default"))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("the record must exist"));
    assert_eq!(got.content, "body");
    assert_eq!(
        got.frontmatter
            .get("accessCount")
            .and_then(JsonValue::as_f64),
        Some(5.0)
    );
    assert_eq!(
        got.frontmatter
            .get("lastAccessed")
            .and_then(JsonValue::as_str),
        Some("2026-03-02T00:00:00.000Z")
    );
    assert_eq!(storage.memory_revision().await.ok().flatten(), proj);
    assert_ne!(store.state().revision().await.ok(), rev);
    assert!(
        storage
            .get_memory_by_id("mem-1", Some("other"))
            .await
            .ok()
            .flatten()
            .is_none()
    );
}

#[tokio::test]
async fn a_memory_id_cannot_move_namespaces_by_writing() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-");
    let storage = open(dir.path()).storage();
    let w = |ns: &str| MemoryWrite {
        frontmatter: MemoryFrontmatter::new(
            "mem-1",
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            ns,
        ),
        content: "x".to_owned(),
    };
    assert!(storage.write_memory(w("a")).await.is_ok());
    let err = storage
        .write_memory(w("b"))
        .await
        .err()
        .unwrap_or_else(|| panic!("a cross-namespace overwrite must be refused"));
    assert_eq!(
        err.to_string(),
        "Memory id already belongs to another namespace"
    );
    let err = storage
        .read_memory_by_locator(Path::new("postgres:x:mem-1"))
        .await
        .err()
        .unwrap_or_else(|| panic!("a foreign locator must be refused"));
    assert!(err.to_string().contains("does not belong"), "{err}");
}

#[tokio::test]
async fn aliases_move_the_projection_revision_and_journals_do_not() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-");
    let state = open(dir.path()).state();
    let p0 = state.projection_revision().await.ok().flatten();
    state
        .append("team/ingest-journal.jsonl", "{}\n")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(state.projection_revision().await.ok().flatten(), p0);
    state
        .append("team/aliases.jsonl", "{}\n")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_ne!(state.projection_revision().await.ok().flatten(), p0);
}

#[tokio::test]
async fn state_reads_mixed_text_and_blob_as_one_byte_stream() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-bytes-");
    let store = open(dir.path());
    let conn = Connection::open(store.path()).unwrap_or_else(|err| panic!("{err}"));
    let prefix = " {\"label\":\"é\\u0000\"}\n\0";
    conn.execute(
        "insert into documents(key, body) values (?1, ?2)",
        ("team/mixed", prefix),
    )
    .unwrap_or_else(|err| panic!("{err}"));
    // Decode only after joining rows: the UTF-8 character crosses a BLOB/TEXT boundary.
    conn.execute(
        "insert into stream_entries(key, body) values (?1, ?2)",
        ("team/mixed", &[0xf0_u8, 0x9f][..]),
    )
    .unwrap_or_else(|err| panic!("{err}"));
    conn.execute(
        "insert into stream_entries(key, body) values ('team/mixed', cast(x'98800A' as text))",
        [],
    )
    .unwrap_or_else(|err| panic!("{err}"));
    drop(conn);
    let state = open(dir.path()).state();
    let expected = format!("{prefix}\u{1f600}\n");
    assert_eq!(
        state
            .read("team/mixed")
            .await
            .unwrap_or_else(|err| panic!("{err}")),
        Some(expected.clone()),
    );
    for want in 1..=expected.len() + 1 {
        let tail = state
            .read_tail("team/mixed", want)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("resource must exist"));
        assert_eq!(
            tail,
            crate::port::tail_of(expected.as_bytes(), want, expected.len() as i64)
        );
    }
}

#[tokio::test]
async fn state_rejects_numeric_bodies_in_documents_and_streams() {
    let dir = crate::tests_support::temp_dir("nevermem-sqlite-types-");
    let store = open(dir.path());
    let conn = Connection::open(store.path()).unwrap_or_else(|err| panic!("{err}"));
    for table in ["documents", "stream_entries"] {
        for (value, kind) in [("7", "Integer"), ("7.5", "Real")] {
            let key = format!("team/{table}/{kind}");
            conn.execute(
                &format!("insert into {table}(key, body) values (?1, {value})"),
                [&key],
            )
            .unwrap_or_else(|err| panic!("{err}"));
            for result in [
                store.state().read(&key).await.map(|_| ()),
                store.state().read_tail(&key, 10).await.map(|_| ()),
            ] {
                let error = result
                    .err()
                    .unwrap_or_else(|| panic!("numeric body must fail"));
                assert!(
                    error
                        .to_string()
                        .contains(&format!("Invalid column type {kind}")),
                    "{error}",
                );
            }
        }
    }
}
