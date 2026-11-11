use super::*;
use crate::port::StateStore;

fn open(dir: &Path) -> SqliteStore {
    open_sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|err| panic!("{err}"))
}

fn queue_line(n: usize) -> String {
    format!(
        "{{\"at\":\"2026-11-01T00:00:00.000Z\",\"n\":{n},\"pad\":\"{}\"}}\n",
        "x".repeat(250)
    )
}

#[tokio::test]
async fn a_queue_body_written_whole_is_split_into_rows_in_order_and_survives_a_rollback() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-chunk-");
    let key = "team/ingest-queue.jsonl";
    let lines = 30_000;
    let head: String = (0..lines).map(queue_line).collect();
    assert!(head.len() > crate::chunking::SLICE);
    let path = {
        let store = open(dir.path());
        let state = store.state();
        state
            .write(key, &head)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        for n in lines..lines + 3 {
            state
                .append(key, &queue_line(n))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        store.path().to_path_buf()
    };
    let mut conn = rusqlite::Connection::open(&path).unwrap_or_else(|e| panic!("{e}"));
    {
        let tx = conn.transaction().unwrap_or_else(|e| panic!("{e}"));
        chunk::chunk_documents(&tx).unwrap_or_else(|e| panic!("{e}"));
        drop(tx);
    }
    let count = |table: &str| -> i64 {
        conn.query_row(
            &format!("select count(*) from {table} where key = ?1"),
            [key],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("{e}"))
    };
    assert_eq!(
        (count("documents"), count("stream_entries")),
        (1, 3),
        "a rolled-back split changes nothing"
    );
    drop(conn);

    let state = open(dir.path()).state();
    let all = state.read(key).await.ok().flatten().unwrap_or_default();
    let want: String = (0..lines + 3).map(queue_line).collect();
    assert_eq!(all, want);
    let (lo, hi) = state
        .stream_bounds(key)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0));
    assert!(lo > 0 && hi >= lo, "no whole body is left: {lo}..{hi}");
    assert_eq!(state.stream_count(key).await.ok(), Some(lines as u64 + 3));
    let first = state.stream_seek(key, lo, 2).await.unwrap_or_default();
    assert_eq!(first[0].1, queue_line(0));
    assert_eq!(first[1].1, queue_line(1));
    let tail = state.stream_seek(key, hi, 5).await.unwrap_or_default();
    assert_eq!(
        tail.last().map(|t| t.1.clone()),
        Some(queue_line(lines + 2))
    );
    let nth = state.stream_nth(key, 10).await.ok().flatten();
    assert!(nth.is_some_and(|s| s > lo));

    let again = open(dir.path()).state();
    assert_eq!(again.stream_count(key).await.ok(), Some(lines as u64 + 3));
    assert_eq!(
        again.read(key).await.ok().flatten().as_deref(),
        Some(want.as_str())
    );
}

#[tokio::test]
async fn rewriting_rows_in_place_keeps_their_sequence_and_an_empty_body_removes_the_row() {
    let dir = crate::tests_support::temp_dir("memory-sqlite-replace-");
    let state = open(dir.path()).state();
    let key = "team/ingest-queue.jsonl";
    for n in 0..4 {
        state
            .append(key, &queue_line(n))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let rows = state.stream_seek(key, 1, 10).await.unwrap_or_default();
    state
        .stream_replace_many(
            key,
            &[
                (rows[1].0, "{\"n\":1}\n".to_owned()),
                (rows[2].0, String::new()),
            ],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let after = state.stream_seek(key, 1, 10).await.unwrap_or_default();
    assert_eq!(after.len(), 3);
    assert_eq!(after[1], (rows[1].0, "{\"n\":1}\n".to_owned()));
    assert_eq!(after[2].0, rows[3].0);
}
