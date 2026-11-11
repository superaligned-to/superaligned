use super::*;
use crate::port::StateStore;

fn queue_line(n: usize) -> String {
    format!(
        "{{\"at\":\"2026-11-01T00:00:00.000Z\",\"n\":{n},\"pad\":\"{}\"}}\n",
        "x".repeat(250)
    )
}

async fn open_at(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache: None,
    })
    .await
    .unwrap_or_else(|err| panic!("{err}"))
}

#[tokio::test]
async fn a_queue_body_written_whole_is_split_into_rows_in_order_and_survives_a_rollback() {
    let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL chunk test skipped: MEMORY_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_chunk_{}", uuid::Uuid::new_v4().simple());
    let key = "team/ingest-queue.jsonl";
    let lines = 30_000;
    let head: String = (0..lines).map(queue_line).collect();
    assert!(head.len() > crate::chunking::SLICE);
    let store = open_at(&url, &schema).await;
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
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    let config: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let driver = tokio::spawn(connection);
    client
        .batch_execute(&format!("set search_path to {schema}"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    client
        .execute("begin", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    chunk::split(&client, key)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    client
        .execute("rollback", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let count = |sql: &'static str| {
        let client = &client;
        async move {
            client
                .query_one(sql, &[&key])
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .get::<_, i64>(0)
        }
    };
    assert_eq!(
        (
            count("select count(*) from documents where key = $1").await,
            count("select count(*) from stream_entries where key = $1").await
        ),
        (1, 3),
        "a rolled-back split changes nothing"
    );

    let state = open_at(&url, &schema).await.state();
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

    let rows = state.stream_seek(key, lo, 3).await.unwrap_or_default();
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
    let after = state.stream_seek(key, lo, 3).await.unwrap_or_default();
    assert_eq!(after[1], (rows[1].0, "{\"n\":1}\n".to_owned()));
    assert_ne!(after[2].0, rows[2].0);
    assert_eq!(state.stream_count(key).await.ok(), Some(lines as u64 + 2));

    let again = open_at(&url, &schema).await.state();
    assert_eq!(again.stream_count(key).await.ok(), Some(lines as u64 + 2));
    drop(client);
    let _ = driver.await;
    crate::tests_support::drop_schema(&url, &schema).await;
}
