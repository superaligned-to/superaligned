use std::future::Future;
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, Row, types::ValueRef};

use super::{Bump, Db};
use crate::lock::with_key_lock;
use crate::port::{StateStore, StateStoreKind, StoreError, TailRead, resource_key};

// Stats writers bind TEXT; StateStore writers bind BLOB. Both hold the same
// serialized bytes. Borrow them without decoding each row or coercing invalid
// scalar values, then copy directly into the combined resource buffer.
fn body_bytes<'r>(row: &'r Row<'_>) -> rusqlite::Result<&'r [u8]> {
    match row.get_ref(0)? {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Ok(bytes),
        value => Err(rusqlite::Error::InvalidColumnType(
            0,
            row.as_ref().column_name(0)?.to_owned(),
            value.data_type(),
        )),
    }
}

#[derive(Clone)]
pub struct SqliteStateStore {
    db: Arc<Db>,
}

impl SqliteStateStore {
    pub(crate) fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub(super) fn db(&self) -> &Arc<Db> {
        &self.db
    }

    #[must_use]
    pub fn identity(&self) -> &str {
        &self.db.identity
    }

    fn lock_id(&self, key: &str) -> String {
        format!("sqlite\u{0}{}\u{0}{key}", self.db.path.display())
    }

    async fn mutate<F>(&self, key: &str, f: F) -> Result<(), StoreError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>, &str) -> Result<(), StoreError> + Send + 'static,
    {
        resource_key(key)?;
        let owned = key.to_owned();
        let bump = Bump {
            projection: key.ends_with("/aliases.jsonl"),
            vectors: false,
            changed: None,
        };
        with_key_lock(&self.lock_id(key), || {
            self.db.mutate(move |tx| {
                f(tx, &owned)?;
                Ok(((), Some(bump)))
            })
        })
        .await
    }
}

impl StateStore for SqliteStateStore {
    fn kind(&self) -> StateStoreKind {
        StateStoreKind::Sqlite
    }

    async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        resource_key(key)?;
        let key = key.to_owned();
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let doc: Option<Vec<u8>> = tx
                    .query_row("select body from documents where key = ?1", [&key], |r| {
                        Ok(body_bytes(r)?.to_vec())
                    })
                    .optional()?;
                let mut stmt =
                    tx.prepare("select body from stream_entries where key = ?1 order by sequence")?;
                let mut rows = stmt.query([&key])?;
                let mut found = doc.is_some();
                let mut buf = doc.unwrap_or_default();
                while let Some(row) = rows.next()? {
                    found = true;
                    buf.extend_from_slice(body_bytes(row)?);
                }
                Ok(found.then(|| {
                    String::from_utf8(buf)
                        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
                }))
            })
            .await
    }

    fn has_stream_seek(&self) -> bool {
        true
    }

    async fn stream_bounds(&self, key: &str) -> Result<Option<(i64, i64)>, StoreError> {
        resource_key(key)?;
        let key = key.to_owned();
        self.db
            .call(move |conn| {
                let doc: Option<i64> = conn
                    .query_row("select 1 from documents where key = ?1", [&key], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let (lo, hi): (Option<i64>, Option<i64>) = conn.query_row(
                    "select min(sequence), max(sequence) from stream_entries where key = ?1",
                    [&key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                Ok(match (doc, lo, hi) {
                    (Some(_), _, hi) => Some((0, hi.unwrap_or(0))),
                    (None, Some(lo), Some(hi)) => Some((lo, hi)),
                    _ => None,
                })
            })
            .await
    }

    async fn stream_seek(
        &self,
        key: &str,
        from: i64,
        limit: usize,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        resource_key(key)?;
        let key = key.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .call(move |conn| {
                let mut out = Vec::new();
                if from <= 0 {
                    let doc: Option<Vec<u8>> = conn
                        .query_row("select body from documents where key = ?1", [&key], |r| {
                            Ok(body_bytes(r)?.to_vec())
                        })
                        .optional()?;
                    if let Some(bytes) = doc {
                        out.push((0, String::from_utf8_lossy(&bytes).into_owned()));
                    }
                }
                let room = limit.saturating_sub(i64::try_from(out.len()).unwrap_or(0));
                let mut stmt = conn.prepare(
                    "select sequence, body from stream_entries where key = ?1 and sequence >= ?2 \
                     order by sequence limit ?3",
                )?;
                let mut rows = stmt.query((&key, from, room))?;
                while let Some(row) = rows.next()? {
                    let seq: i64 = row.get(0)?;
                    let bytes = match row.get_ref(1)? {
                        ValueRef::Text(b) | ValueRef::Blob(b) => b,
                        other => {
                            return Err(rusqlite::Error::InvalidColumnType(
                                1,
                                "body".to_owned(),
                                other.data_type(),
                            )
                            .into());
                        }
                    };
                    out.push((seq, String::from_utf8_lossy(bytes).into_owned()));
                }
                Ok(out)
            })
            .await
    }

    async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        let body = body.as_bytes().to_vec();
        self.mutate(key, move |tx, key| {
            tx.execute("delete from stream_entries where key = ?1", [key])?;
            tx.execute(
                "insert into documents(key, body) values (?1, ?2) \
                 on conflict(key) do update set body = excluded.body",
                (key, &body),
            )?;
            Ok(())
        })
        .await
    }

    async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        let body = body.as_bytes().to_vec();
        self.mutate(key, move |tx, key| {
            tx.execute(
                "insert into stream_entries(key, body) values (?1, ?2)",
                (key, &body),
            )?;
            Ok(())
        })
        .await
    }

    async fn remove(&self, key: &str) -> Result<(), StoreError> {
        self.mutate(key, |tx, key| {
            tx.execute("delete from documents where key = ?1", [key])?;
            tx.execute("delete from stream_entries where key = ?1", [key])?;
            Ok(())
        })
        .await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        if !prefix.is_empty() {
            resource_key(prefix.strip_suffix('/').unwrap_or(prefix))?;
        }
        let prefix = prefix.to_owned();
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "with recursive streams(key) as ( \
                       select min(key) from stream_entries \
                       union all \
                       select (select min(s.key) from stream_entries s where s.key > streams.key) \
                       from streams where streams.key is not null) \
                     select key from documents where substr(key, 1, length(?1)) = ?1 \
                     union select key from streams \
                       where key is not null and substr(key, 1, length(?1)) = ?1 \
                     order by key",
                )?;
                let mut keys = stmt
                    .query_map([&prefix], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                keys.retain(|k| !crate::renames::is_marker(k));
                Ok(keys)
            })
            .await
    }

    async fn stream_count(&self, key: &str) -> Result<u64, StoreError> {
        resource_key(key)?;
        let key = key.to_owned();
        self.db
            .call(move |conn| {
                let n: i64 = conn.query_row(
                    "select count(*) from stream_entries where key = ?1",
                    [&key],
                    |r| r.get(0),
                )?;
                Ok(u64::try_from(n).unwrap_or(0))
            })
            .await
    }

    async fn stream_nth(&self, key: &str, n: u64) -> Result<Option<i64>, StoreError> {
        resource_key(key)?;
        let key = key.to_owned();
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        self.db
            .call(move |conn| {
                Ok(conn
                    .query_row(
                        "select sequence from stream_entries where key = ?1 order by sequence limit 1 offset ?2",
                        (&key, n),
                        |r| r.get(0),
                    )
                    .optional()?)
            })
            .await
    }

    async fn stream_replace_many(
        &self,
        key: &str,
        entries: &[(i64, String)],
    ) -> Result<(), StoreError> {
        let entries: Vec<(i64, Vec<u8>)> = entries
            .iter()
            .map(|(s, b)| (*s, b.as_bytes().to_vec()))
            .collect();
        self.mutate(key, move |tx, key| {
            let mut upd =
                tx.prepare("update stream_entries set body = ?3 where key = ?1 and sequence = ?2")?;
            let mut del =
                tx.prepare("delete from stream_entries where key = ?1 and sequence = ?2")?;
            for (seq, body) in &entries {
                if body.is_empty() {
                    del.execute((key, seq))?;
                } else {
                    upd.execute((key, seq, body))?;
                }
            }
            Ok(())
        })
        .await
    }

    fn has_read_tail(&self) -> bool {
        true
    }

    async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        if resource_key(key).is_err() {
            return Ok(None);
        }
        let key = key.to_owned();
        let want = bytes.max(1);
        self.db
            .call(move |conn| {
                let mut parts: Vec<Vec<u8>> = Vec::new();
                let mut acc = 0usize;
                let mut last = i64::MAX;
                {
                    let mut stmt = conn.prepare(
                        "select sequence, body from stream_entries where key = ?1 \
                         order by sequence desc",
                    )?;
                    let mut rows = stmt.query([&key])?;
                    while let Some(row) = rows.next()? {
                        last = row.get(0)?;
                        let bytes = match row.get_ref(1)? {
                            ValueRef::Text(b) | ValueRef::Blob(b) => b.to_vec(),
                            other => {
                                return Err(rusqlite::Error::InvalidColumnType(
                                    1,
                                    "body".to_owned(),
                                    other.data_type(),
                                )
                                .into());
                            }
                        };
                        acc += bytes.len();
                        parts.push(bytes);
                        if acc >= want {
                            break;
                        }
                    }
                }
                let more_stream: bool = last != i64::MAX
                    && conn
                        .query_row(
                            "select 1 from stream_entries where key = ?1 and sequence < ?2 limit 1",
                            (&key, last),
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                let doc: Option<Vec<u8>> = conn
                    .query_row("select body from documents where key = ?1", [&key], |r| {
                        Ok(body_bytes(r)?.to_vec())
                    })
                    .optional()?;
                if parts.is_empty() && doc.is_none() {
                    return Ok(None);
                }
                let mut older = more_stream;
                if let Some(doc) = doc {
                    if !more_stream && acc < want {
                        parts.push(doc);
                    } else {
                        older = true;
                    }
                }
                Ok(Some(crate::port::tail_of_parts(&parts, want, older)))
            })
            .await
    }

    async fn revision(&self) -> Result<String, StoreError> {
        self.db.counter("revision").await
    }

    async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        self.db.counter("projection_revision").await.map(Some)
    }

    async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        with_key_lock(&self.lock_id(key), work).await
    }

    async fn close(&self) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::body_bytes;
    use rusqlite::{Connection, Error, types::Value};

    #[test]
    fn body_boundary_preserves_binary_and_text_bytes_and_rejects_scalar_types() {
        let conn = Connection::open_in_memory().unwrap_or_else(|err| panic!("{err}"));
        for value in [
            Value::Blob(vec![0, 0xff, 0xc3, 0xa9]),
            Value::Text(" \0é\n".to_owned()),
        ] {
            let expected = match &value {
                Value::Blob(bytes) => bytes.as_slice(),
                Value::Text(text) => text.as_bytes(),
                _ => unreachable!(),
            };
            let bytes = conn
                .query_row("select ?1 as body", [&value], |row| {
                    Ok(body_bytes(row)?.to_vec())
                })
                .unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(bytes, expected);
        }
        for value in [Value::Null, Value::Integer(7), Value::Real(7.5)] {
            let result = conn.query_row("select ?1 as body", [&value], |row| {
                body_bytes(row).map(|_| ())
            });
            assert!(matches!(
                result,
                Err(Error::InvalidColumnType(0, name, kind))
                    if name == "body" && kind == value.data_type()
            ));
        }
    }
}
