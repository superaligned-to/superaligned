use super::*;
use crate::port::{StateStore, StorageLike};
use bfm_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use serde_json::Value;

fn open(dir: &Path) -> SqliteStore {
    open_sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"))
}

#[test]
fn sqlite_urls_name_a_file() {
    for (url, path) in [
        (
            "sqlite:///Users/me/.bfm/data/memory.sqlite3",
            "/Users/me/.bfm/data/memory.sqlite3",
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
async fn schema_version_reports_current_and_stale() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
    let store = open(dir.path());
    let storage = store.storage();
    assert_eq!(
        storage.schema_version().await.ok(),
        Some(Some((schema::VERSION, schema::VERSION)))
    );
    store
        .db
        .call(|conn| Ok(conn.execute("update schema_version set version = 3", [])?))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        storage.schema_version().await.ok(),
        Some(Some((3, schema::VERSION)))
    );
}

#[tokio::test]
async fn a_reopened_file_keeps_its_identity_and_refuses_a_newer_schema() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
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
    conn.execute("update schema_version set version = 5", [])
        .unwrap_or_else(|err| panic!("{err}"));
    drop(conn);
    let err = open_sqlite(&dir.path().join(DEFAULT_FILE))
        .err()
        .unwrap_or_else(|| panic!("a newer schema must be refused"));
    assert_eq!(
        err.to_string(),
        "Unsupported SQLite storage schema version: 5"
    );
}

#[tokio::test]
async fn counters_bump_in_sql_and_move_only_the_plain_revision() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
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
        got.frontmatter.get("accessCount").and_then(Value::as_f64),
        Some(5.0)
    );
    assert_eq!(
        got.frontmatter.get("lastAccessed").and_then(Value::as_str),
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
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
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
async fn aliases_move_the_projection_revision_and_queues_do_not() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
    let state = open(dir.path()).state();
    let p0 = state.projection_revision().await.ok().flatten();
    state
        .append("team/ingest-log.jsonl", "{}\n")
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
    let dir = crate::tests_support::temp_dir("memory-sqlite-bytes-");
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
            crate::port::tail_of_parts(&[expected.as_bytes().to_vec()], want, false)
        );
    }
}

#[tokio::test]
async fn state_rejects_numeric_bodies_in_documents_and_streams() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-types-");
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

fn vrow(hash: &str, id: &str, v: Vec<f32>) -> crate::vectors::VectorRow {
    crate::vectors::VectorRow {
        namespace: "team".to_owned(),
        space_id: "m@3".to_owned(),
        hash: hash.to_owned(),
        memory_id: id.to_owned(),
        v,
    }
}

#[tokio::test]
async fn own_vector_writes_patch_the_cache_and_foreign_ones_drop_it() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-vcache-");
    let store = open(dir.path());
    let vx = store.vectors();
    let space = crate::vectors::SpaceHeader {
        id: "m@3".to_owned(),
        model: "m".to_owned(),
        dimensions: 3,
        revision: None,
    };
    let ns = vec!["team".to_owned()];
    let ok = |r: Result<(), StoreError>| r.unwrap_or_else(|e| panic!("{e}"));
    ok(vx
        .upsert(&space, vec![vrow("h1", "m1", vec![3.0, 0.0, 0.0])])
        .await);
    let hits = vx
        .search(&ns, "m@3", &[1.0, 0.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hits.len(), 1);
    assert!((hits[0].score - 1.0).abs() < 1e-6);
    let held = |vx: &SqliteVectors| vx.cache.lock().map(|c| c.0.clone()).unwrap_or_default();
    let before = held(&vx);

    ok(vx
        .upsert(&space, vec![vrow("h2", "m2", vec![0.0, 2.0, 0.0])])
        .await);
    let after = held(&vx);
    assert_ne!(before, after);
    assert_eq!(after, vx.revision().await.unwrap_or_else(|e| panic!("{e}")));
    let cached = vx
        .cache
        .lock()
        .map(|c| c.1.values().map(|l| l.len()).sum::<usize>())
        .unwrap_or(0);
    assert_eq!(
        cached, 2,
        "the write patched the cached list instead of dropping it"
    );

    ok(vx.forget("team", "m1").await);
    let hits = vx
        .search(&ns, "m@3", &[1.0, 1.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        hits.iter()
            .map(|h| h.memory_id.as_str())
            .collect::<Vec<_>>(),
        ["m2"]
    );

    let other = store.vectors();
    ok(other
        .upsert(&space, vec![vrow("h3", "m3", vec![0.0, 0.0, 1.0])])
        .await);
    let hits = vx
        .search(&ns, "m@3", &[0.0, 0.0, 1.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        hits[0].memory_id, "m3",
        "a write this cache did not see reloads it"
    );
}

#[test]
fn unit_dot_over_normalized_rows_is_cosine() {
    use crate::vectors::{cosine, normalized, unit_dot};
    let mut seed = 7u64;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((seed >> 33) as f32 / (1u64 << 31) as f32) - 0.5
    };
    for dims in [1usize, 3, 16, 17, 1024] {
        let a: Vec<f32> = (0..dims).map(|_| next()).collect();
        let b: Vec<f32> = (0..dims).map(|_| next()).collect();
        let got = unit_dot(&normalized(&a), &normalized(&b));
        assert!((got - cosine(&a, &b)).abs() < 1e-5, "{dims}: {got}");
    }
    assert_eq!(
        unit_dot(&normalized(&[0.0, 0.0]), &normalized(&[1.0, 0.0])),
        0.0
    );
}

fn related(id: &str, items: &[(&str, &str)]) -> MemoryWrite {
    let mut fm = MemoryFrontmatter::new(
        id,
        MemoryCategory::Fact,
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "test",
        "default",
    );
    fm.set("entityRef", "module:billing");
    fm.set(
        "relations",
        Value::Array(
            items
                .iter()
                .map(|(kind, target)| {
                    Value::Object(
                        vec![
                            ("type".to_owned(), (*kind).into()),
                            ("target".to_owned(), (*target).into()),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
                .collect(),
        ),
    );
    MemoryWrite {
        frontmatter: fm,
        content: "body".to_owned(),
    }
}

async fn relations_of(store: &SqliteStore, id: &str) -> Vec<(String, String)> {
    let facts = store
        .storage()
        .graph_facts(&["default".to_owned()])
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .unwrap_or_default();
    facts
        .into_iter()
        .find(|f| f.id == id)
        .map(|f| f.relations)
        .unwrap_or_default()
}

#[tokio::test]
async fn relations_are_stored_beside_the_graph_row_and_replaced_on_a_rewrite() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
    let store = open(dir.path());
    let storage = store.storage();
    storage
        .write_memory(related("rel-1", &[("depends_on", "module:auth")]))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    storage
        .write_memory(related("rel-2", &[("owned_by", "person:ann")]))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        relations_of(&store, "rel-1").await,
        [("depends_on".to_owned(), "module:auth".to_owned())]
    );
    assert_eq!(
        relations_of(&store, "rel-2").await,
        [("owned_by".to_owned(), "person:ann".to_owned())]
    );
    storage
        .write_memory(related(
            "rel-1",
            &[("owned_by", "person:bob"), ("depends_on", "module:db")],
        ))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        relations_of(&store, "rel-1").await,
        [
            ("owned_by".to_owned(), "person:bob".to_owned()),
            ("depends_on".to_owned(), "module:db".to_owned())
        ]
    );
}

#[tokio::test]
async fn relations_go_with_their_record() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-");
    let store = open(dir.path());
    store
        .storage()
        .write_memory(related("rel-1", &[("depends_on", "module:auth")]))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let conn =
        Connection::open(dir.path().join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"));
    conn.pragma_update(None, "foreign_keys", "ON")
        .unwrap_or_else(|err| panic!("{err}"));
    let count = |conn: &Connection| -> i64 {
        conn.query_row("select count(*) from entity_relations", [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|err| panic!("{err}"))
    };
    assert_eq!(count(&conn), 1);
    conn.execute("delete from memories where id = 'rel-1'", [])
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(count(&conn), 0);
}

#[tokio::test]
async fn earlier_state_names_are_renamed_once_and_a_clash_is_left_alone() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-renames-");
    let path = {
        let store = open(dir.path());
        let state = store.state();
        for (k, body) in [
            ("team/ingest-journal.jsonl", "{\"a\":1}\n"),
            ("team/ingest-journal.jsonl", "{\"a\":2}\n"),
            ("ops/ingest-journal.jsonl", "old\n"),
            ("ops/ingest-log.jsonl", "new\n"),
            ("kit/ingest-queue.jsonl", "{\"q\":1}\n"),
        ] {
            state
                .append(k, body)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        state
            .write("team/recall-journal-dropped.json", "{\"dropped\":1}\n")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        store.path().to_path_buf()
    };
    let conn = Connection::open(&path).unwrap_or_else(|e| panic!("{e}"));
    conn.execute(
        "delete from documents where key = ?1",
        [crate::renames::MARKER],
    )
    .unwrap_or_else(|e| panic!("{e}"));
    drop(conn);
    let state = open(dir.path()).state();
    let read = |k: &'static str| {
        let state = state.clone();
        async move { state.read(k).await.ok().flatten() }
    };
    assert_eq!(
        read("team/ingest-log.jsonl").await.as_deref(),
        Some("{\"a\":1}\n{\"a\":2}\n")
    );
    assert_eq!(read("team/ingest-journal.jsonl").await, None);
    assert_eq!(
        read("kit/ingest-log.jsonl").await.as_deref(),
        Some("{\"q\":1}\n")
    );
    assert_eq!(read("kit/ingest-queue.jsonl").await, None);
    assert_eq!(
        read("team/recall-log-dropped.json").await.as_deref(),
        Some("{\"dropped\":1}\n")
    );
    assert_eq!(
        read("ops/ingest-journal.jsonl").await.as_deref(),
        Some("old\n")
    );
    assert_eq!(read("ops/ingest-log.jsonl").await.as_deref(), Some("new\n"));
    assert!(read(crate::renames::MARKER).await.is_some());
    let again = open(dir.path()).state();
    assert_eq!(
        again
            .read("team/ingest-log.jsonl")
            .await
            .ok()
            .flatten()
            .as_deref(),
        Some("{\"a\":1}\n{\"a\":2}\n")
    );
}
