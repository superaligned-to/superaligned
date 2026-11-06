use memory_core::stats::MemoryStats;

use crate::port::StoreError;

pub fn key(namespace: &str) -> String {
    format!(
        "stats/{}/memories.json",
        memory_core::namespaces::encode_namespace(namespace)
    )
}

pub fn decode(body: &str) -> Result<MemoryStats, StoreError> {
    serde_json::from_str(body).map_err(|err| StoreError::message(err.to_string()))
}

pub fn encode(row: &MemoryStats) -> Result<String, StoreError> {
    serde_json::to_string(row).map_err(|err| StoreError::message(err.to_string()))
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |time| time.as_millis() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::{StateStore, StorageFactory, StorageLike};
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};

    async fn check<S: StorageLike>(store: S) {
        for id in ["a", "b"] {
            store
                .write_memory(MemoryWrite {
                    frontmatter: MemoryFrontmatter::new(
                        id,
                        MemoryCategory::Fact,
                        "2026-01-01T00:00:00.000Z",
                        "2026-01-01T00:00:00.000Z",
                        "test",
                        "main",
                    ),
                    content: format!("memory {id}"),
                })
                .await
                .unwrap_or_else(|err| panic!("{err}"));
        }
        store
            .rebuild_stats("main", now_ms())
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let persisted = store
            .read_stats("main")
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("missing rebuilt stats"));
        store
            .write_stats("main", &persisted)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            store
                .read_stats("main")
                .await
                .unwrap_or_else(|err| panic!("{err}")),
            Some(persisted)
        );
        let mut current = store
            .current_memory_ids(
                "main",
                &["a".to_owned(), "b".to_owned(), "missing".to_owned()],
                now_ms(),
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        current.sort();
        assert_eq!(current, ["a", "b"]);
        assert!(
            store
                .current_memory_ids("private", &["a".to_owned()], now_ms())
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .is_empty()
        );
        store
            .record_access_many(
                &[
                    "a".to_owned(),
                    "b".to_owned(),
                    "a".to_owned(),
                    "missing".to_owned(),
                ],
                "2026-10-22T00:00:00.000Z",
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        for (id, count) in [("a", 2.0), ("b", 1.0)] {
            let file = store
                .get_memory_by_id(id, None)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(
                file.frontmatter
                    .get("accessCount")
                    .and_then(|value| value.as_f64()),
                Some(count)
            );
        }
        store
            .record_access("a", "2026-10-23T00:00:00.000Z")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let b = store
            .get_memory_by_id("b", None)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("missing b"));
        store
            .remove_memory_file(std::path::Path::new(&b.locator))
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let mut incremental = store
            .read_stats("main")
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("missing stats"));
        let now = now_ms();
        incremental.advance(now);
        let rebuilt = store
            .rebuild_stats("main", now)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(incremental, rebuilt);
    }

    #[tokio::test]
    async fn filesystem_and_sqlite_deltas_match_rebuilds() {
        let dir = crate::tests_support::temp_dir("nevermem-stats-");
        check(crate::filesystem::FS_STORAGE_FACTORY.create(&dir.path().join("fs"))).await;
        let db = crate::sqlite::open_sqlite(&dir.path().join("sqlite.db"))
            .unwrap_or_else(|err| panic!("{err}"));
        check(db.storage()).await;
    }

    async fn wait_for_blocked(
        backend: &std::sync::Arc<crate::postgres::Backend>,
        pid: i32,
        count: i64,
    ) {
        let conn = backend
            .work_client()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let row = conn.client().query_one("select count(*) from pg_stat_activity where $1::int=any(pg_blocking_pids(pid))", &[&pid]).await.unwrap_or_else(|err| panic!("{err}"));
                if row.get::<_, i64>(0) >= count { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|err| panic!("batch never reached the expected lock wait: {err}"));
    }

    async fn check_pg_late_insert(store: &crate::postgres::PostgresStore) {
        let backend = store.backend();
        let blocker = backend
            .work_client()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        blocker
            .client()
            .batch_execute("begin; select id from memories where id='d' for update")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let pid: i32 = blocker
            .client()
            .query_one("select pg_backend_pid()", &[])
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0);
        let storage = store.storage();
        let runner = storage.clone();
        let batch = tokio::spawn(async move {
            runner
                .record_access_many(
                    &["d".to_owned(), "late-insert".to_owned()],
                    "2026-10-24T00:00:00.000Z",
                )
                .await
        });
        wait_for_blocked(&backend, pid, 1).await;
        storage
            .write_memory(MemoryWrite {
                frontmatter: MemoryFrontmatter::new(
                    "late-insert",
                    MemoryCategory::Fact,
                    "2026-01-01T00:00:00.000Z",
                    "2026-01-01T00:00:00.000Z",
                    "test",
                    "main",
                ),
                content: "arrived after the locked snapshot".to_owned(),
            })
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        blocker
            .client()
            .batch_execute("commit")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        drop(blocker);
        batch
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|err| panic!("{err}"));
        let inserted = storage
            .get_memory_by_id("late-insert", None)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("late insert missing"));
        assert_eq!(
            inserted
                .frontmatter
                .get("accessCount")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0),
            0.0
        );
    }

    async fn check_pg_move_and_batch_lock_order(store: &crate::postgres::PostgresStore) {
        let backend = store.backend();
        let storage = store.storage();
        let src = storage
            .get_memory_by_id("f", None)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("f missing"));
        let mut fm = src.frontmatter.clone();
        fm.set("namespace", "main");
        let blocker = backend
            .work_client()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        blocker
            .client()
            .batch_execute("begin")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let pid: i32 = blocker
            .client()
            .query_one("select pg_backend_pid()", &[])
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0);
        let lock = format!("{}:state:{}", store.state().identity(), key("main"));
        blocker
            .client()
            .query(crate::schema::ADVISORY_XACT_LOCK, &[&lock])
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let reader = storage.clone();
        let batch = tokio::spawn(async move {
            reader
                .record_access_many(
                    &["c".to_owned(), "e".to_owned()],
                    "2026-10-24T00:00:00.000Z",
                )
                .await
        });
        wait_for_blocked(&backend, pid, 1).await;
        let mover = storage.clone();
        let moving = tokio::spawn(async move {
            mover
                .move_memory(
                    &src,
                    MemoryWrite {
                        frontmatter: fm,
                        content: src.content.clone(),
                    },
                )
                .await
        });
        wait_for_blocked(&backend, pid, 2).await;
        blocker
            .client()
            .batch_execute("commit")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        drop(blocker);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            batch
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|err| panic!("{err}"));
            moving
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|err| panic!("{err}"));
        })
        .await
        .unwrap_or_else(|err| panic!("move and access batch deadlocked: {err}"));
    }

    async fn check_pg_batches(store: &crate::postgres::PostgresStore) {
        let storage = store.storage();
        for (id, ns) in [
            ("c", "main"),
            ("d", "main"),
            ("e", "private"),
            ("f", "private"),
        ] {
            storage
                .write_memory(MemoryWrite {
                    frontmatter: MemoryFrontmatter::new(
                        id,
                        MemoryCategory::Fact,
                        "2026-01-01T00:00:00.000Z",
                        "2026-01-01T00:00:00.000Z",
                        "test",
                        ns,
                    ),
                    content: format!("memory {id}"),
                })
                .await
                .unwrap_or_else(|err| panic!("{err}"));
        }
        storage
            .rebuild_stats("private", now_ms())
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let backend = store.backend();
        {
            let conn = backend
                .work_client()
                .await
                .unwrap_or_else(|err| panic!("{err}"));
            conn.client().batch_execute("create table stats_update_log(key text not null);
                create function count_stats_updates() returns trigger language plpgsql as $$
                begin insert into stats_update_log(key) values(NEW.key); return NEW; end $$;
                create trigger count_stats_updates after update on documents
                  for each row when (NEW.key like 'stats/%/memories.json') execute function count_stats_updates();")
                .await.unwrap_or_else(|err| panic!("{err}"));
        }
        let revision = storage
            .memory_revision()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        storage
            .record_access_many(
                &["f", "c", "d", "c", "e", "missing"].map(str::to_owned),
                "2026-10-23T00:00:00.000Z",
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            storage
                .memory_revision()
                .await
                .unwrap_or_else(|err| panic!("{err}")),
            revision
        );
        let mut tasks = Vec::new();
        for n in 0..8 {
            let storage = storage.clone();
            tasks.push(tokio::spawn(async move {
                let mut ids = ["c", "d", "e", "f"].map(str::to_owned).to_vec();
                if n % 2 == 0 {
                    ids.reverse();
                }
                storage
                    .record_access_many(&ids, "2026-10-22T00:00:00.000Z")
                    .await
                    .unwrap_or_else(|err| panic!("{err}"));
            }));
        }
        for task in tasks {
            task.await.unwrap_or_else(|err| panic!("{err}"));
        }
        storage
            .record_access_many(&["missing".to_owned()], "2026-10-23T00:00:00.000Z")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        for (id, count) in [("c", 10.0), ("d", 9.0), ("e", 9.0), ("f", 9.0)] {
            let file = storage
                .get_memory_by_id(id, None)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(
                file.frontmatter
                    .get("accessCount")
                    .and_then(|value| value.as_f64()),
                Some(count)
            );
            assert_eq!(
                file.frontmatter
                    .get("lastAccessed")
                    .and_then(|value| value.as_str()),
                Some("2026-10-23T00:00:00.000Z")
            );
        }
        {
            let conn = backend
                .work_client()
                .await
                .unwrap_or_else(|err| panic!("{err}"));
            let rows = conn
                .client()
                .query(
                    "select key,count(*) from stats_update_log group by key order by key",
                    &[],
                )
                .await
                .unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(rows.len(), 2);
            for row in rows {
                assert_eq!(
                    row.get::<_, i64>(1),
                    9,
                    "one stats write per namespace per batch"
                );
            }
        }
        let saved = storage
            .read_stats("main")
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("missing stats"));
        store
            .state()
            .write(&key("main"), "invalid stats JSON")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            storage
                .record_access_many(
                    &["c".to_owned(), "e".to_owned()],
                    "2026-10-24T00:00:00.000Z"
                )
                .await
                .is_err()
        );
        for (id, count) in [("c", 10.0), ("e", 9.0)] {
            let file = storage
                .get_memory_by_id(id, None)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(
                file.frontmatter
                    .get("accessCount")
                    .and_then(|value| value.as_f64()),
                Some(count),
                "a failed stats write must roll back every memory increment"
            );
        }
        storage
            .write_stats("main", &saved)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        check_pg_late_insert(store).await;
        check_pg_move_and_batch_lock_order(store).await;
        for ns in ["main", "private"] {
            let mut incremental = storage
                .read_stats(ns)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .unwrap_or_else(|| panic!("missing stats"));
            let now = now_ms();
            incremental.advance(now);
            let rebuilt = storage
                .rebuild_stats(ns, now)
                .await
                .unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(incremental, rebuilt);
        }
    }

    #[tokio::test]
    async fn postgres_bytea_stats_round_trip_and_deltas_match_rebuilds() {
        let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL stats test skipped: MEMORY_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_stats_{}", uuid::Uuid::new_v4().simple());
        let store = crate::postgres::open_postgres_storage(crate::postgres::PostgresOptions {
            url,
            schema: Some(schema.clone()),
            cache: None,
        })
        .await
        .unwrap_or_else(|err| panic!("{err}"));
        check(store.storage()).await;
        check_pg_batches(&store).await;
        let backend = store.backend();
        let conn = backend
            .work_client()
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let body_type: String = conn
            .client()
            .query_one(
                "select pg_typeof(body)::text from documents where key=$1",
                &[&key("main")],
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .get(0);
        assert_eq!(body_type, "bytea");
        conn.client()
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        drop(conn);
        store.close().await.unwrap_or_else(|err| panic!("{err}"));
    }
}
