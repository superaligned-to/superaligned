use tokio_postgres::Client;

use crate::store::chunking::{BATCH_ROWS, Lines, SLICE, is_chunked};
use crate::store::port::StoreError;
use crate::store::schema::{ADVISORY_XACT_LOCK, migrate_lock_key};

fn fail(error: tokio_postgres::Error) -> StoreError {
    StoreError::message(error.to_string())
}

async fn flush(client: &Client, key: &str, rows: &mut Vec<Vec<u8>>) -> Result<(), StoreError> {
    if rows.is_empty() {
        return Ok(());
    }
    client
        .execute(
            "insert into stream_entries(key, body) select $1, b from unnest($2::bytea[]) with ordinality as t(b, n) order by n",
            &[&key, &*rows],
        )
        .await
        .map_err(fail)?;
    rows.clear();
    Ok(())
}

pub(super) async fn split(client: &Client, key: &str) -> Result<(), StoreError> {
    let Some(row) = client
        .query_opt(
            "select octet_length(body)::bigint from documents where key = $1",
            &[&key],
        )
        .await
        .map_err(fail)?
    else {
        return Ok(());
    };
    let total = usize::try_from(row.get::<_, i64>(0)).unwrap_or(0);
    let last: i64 = client
        .query_one(
            "select coalesce(max(sequence), 0) from stream_entries where key = $1",
            &[&key],
        )
        .await
        .map_err(fail)?
        .get(0);
    let mut lines = Lines::default();
    let mut rows: Vec<Vec<u8>> = Vec::new();
    let mut at = 0usize;
    let len = i32::try_from(SLICE).unwrap_or(i32::MAX);
    while at < total {
        let from = i32::try_from(at + 1).unwrap_or(i32::MAX);
        let slice: Vec<u8> = client
            .query_one(
                "select substring(body from $2 for $3) from documents where key = $1",
                &[&key, &from, &len],
            )
            .await
            .map_err(fail)?
            .get(0);
        at += SLICE;
        rows.extend(lines.feed(&slice));
        if rows.len() >= BATCH_ROWS {
            flush(client, key, &mut rows).await?;
        }
    }
    rows.extend(lines.finish());
    flush(client, key, &mut rows).await?;
    client
        .execute(
            "with moved as (delete from stream_entries where key = $1 and sequence <= $2 returning sequence, body) \
             insert into stream_entries(key, body) select $1, body from moved order by sequence",
            &[&key, &last],
        )
        .await
        .map_err(fail)?;
    client
        .execute("delete from documents where key = $1", &[&key])
        .await
        .map_err(fail)?;
    Ok(())
}

/// Splits every ingest-log and recall-log body held whole into one row per line.
/// Each key moves in its own transaction: a crash leaves the body in place and
/// the next open starts that key again.
pub(super) async fn chunk_documents(client: &Client, schema: &str) -> Result<(), StoreError> {
    let keys: Vec<String> = client
        .query("select key from documents order by key", &[])
        .await
        .map_err(fail)?
        .iter()
        .map(|r| r.get::<_, String>(0))
        .filter(|k| is_chunked(k))
        .collect();
    for key in keys {
        client.execute("begin", &[]).await.map_err(fail)?;
        let run = async {
            client
                .execute(ADVISORY_XACT_LOCK, &[&migrate_lock_key(schema)])
                .await
                .map_err(fail)?;
            split(client, &key).await
        };
        match run.await {
            Ok(()) => {
                client.execute("commit", &[]).await.map_err(fail)?;
            }
            Err(error) => {
                let _ = client.execute("rollback", &[]).await;
                return Err(error);
            }
        }
    }
    Ok(())
}
