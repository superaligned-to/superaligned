use std::io::Read;

use rusqlite::{OptionalExtension as _, Transaction};

use crate::chunking::{Lines, SLICE, is_chunked};
use crate::port::StoreError;

fn insert(tx: &Transaction<'_>, key: &str, rows: &mut Vec<Vec<u8>>) -> Result<(), StoreError> {
    let mut st = tx.prepare("insert into stream_entries(key, body) values (?1, ?2)")?;
    for body in rows.drain(..) {
        st.execute((key, &body))?;
    }
    Ok(())
}

fn split(tx: &Transaction<'_>, key: &str, rowid: i64) -> Result<(), StoreError> {
    let last: i64 = tx.query_row(
        "select coalesce(max(sequence), 0) from stream_entries where key = ?1",
        [key],
        |r| r.get(0),
    )?;
    let mut blob = tx.blob_open("main", "documents", "body", rowid, true)?;
    let mut lines = Lines::default();
    let mut rows: Vec<Vec<u8>> = Vec::new();
    let mut buf = vec![0u8; SLICE];
    loop {
        let n = blob.read(&mut buf).map_err(StoreError::from)?;
        if n == 0 {
            break;
        }
        rows.extend(lines.feed(&buf[..n]));
        insert(tx, key, &mut rows)?;
    }
    drop(blob);
    rows.extend(lines.finish());
    insert(tx, key, &mut rows)?;
    tx.execute(
        "insert into stream_entries(key, body) select key, body from stream_entries \
         where key = ?1 and sequence <= ?2 order by sequence",
        (key, last),
    )?;
    tx.execute(
        "delete from stream_entries where key = ?1 and sequence <= ?2",
        (key, last),
    )?;
    tx.execute("delete from documents where key = ?1", [key])?;
    Ok(())
}

/// Splits every ingest-log and recall-log body held whole into one row per line,
/// in the transaction that opens the store.
pub(crate) fn chunk_documents(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let mut found: Vec<(String, i64)> = Vec::new();
    {
        let mut st = tx.prepare("select key, rowid from documents order by key")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (key, rowid) = row?;
            if is_chunked(&key) {
                found.push((key, rowid));
            }
        }
    }
    for (key, rowid) in found {
        let still: Option<i64> = tx
            .query_row("select 1 from documents where key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        if still.is_some() {
            split(tx, &key, rowid)?;
        }
    }
    Ok(())
}
