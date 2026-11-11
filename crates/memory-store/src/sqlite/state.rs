use std::future::Future;
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, Row, types::ValueRef};

use super::{Bump, Db};
use crate::lock::with_key_lock;
use crate::port::{StateStore, StateStoreKind, StoreError, TailRead, resource_key, tail_of};

// Rows whose bytes reach into the last `?2` bytes of the resource (the
// document first, then the stream by sequence), plus the resource's total.
// TEXT bodies occur in existing stats rows; SQLite's TEXT length counts
// characters and stops at NUL, so only the length calculation uses BLOB.
const READ_TAIL: &str = "select body, total from (
  select seq, body, size,
    sum(size) over (order by seq desc rows unbounded preceding) as acc,
    sum(size) over () as total
  from (select 0 as seq, body, length(cast(body as blob)) as size from documents where key = ?1
        union all select sequence, body, length(cast(body as blob)) from stream_entries where key = ?1)
) where acc - size < ?2 order by seq";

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
                keys.retain(|k| k != crate::renames::MARKER);
                Ok(keys)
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
        let n = i64::try_from(want).unwrap_or(i64::MAX);
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(READ_TAIL)?;
                let mut rows = stmt.query((&key, n))?;
                let mut buf = Vec::new();
                let mut total: Option<i64> = None;
                while let Some(row) = rows.next()? {
                    buf.extend_from_slice(body_bytes(row)?);
                    total = Some(row.get(1)?);
                }
                Ok(total.map(|t| tail_of(&buf, want, t)))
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
