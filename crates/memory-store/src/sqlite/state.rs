use std::future::Future;
use std::sync::Arc;

use rusqlite::OptionalExtension as _;

use super::{Bump, Db};
use crate::filesystem::with_key_lock;
use crate::port::{StateStore, StateStoreKind, StoreError, TailRead, resource_key, tail_of};

// Rows whose bytes reach into the last `?2` bytes of the resource (the
// document first, then the stream by sequence), plus the resource's total.
const READ_TAIL: &str = "select body, total from (
  select seq, body,
    sum(length(body)) over (order by seq desc rows unbounded preceding) as acc,
    sum(length(body)) over () as total
  from (select 0 as seq, body from documents where key = ?1
        union all select sequence, body from stream_entries where key = ?1)
) where acc - length(body) < ?2 order by seq";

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
                        r.get(0)
                    })
                    .optional()?;
                let mut stmt =
                    tx.prepare("select body from stream_entries where key = ?1 order by sequence")?;
                let mut rows = stmt.query([&key])?;
                let mut buf = doc.clone().unwrap_or_default();
                let mut found = doc.is_some();
                while let Some(row) = rows.next()? {
                    found = true;
                    buf.extend_from_slice(&row.get::<_, Vec<u8>>(0)?);
                }
                Ok(found.then(|| String::from_utf8_lossy(&buf).into_owned()))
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
                    "select key from documents where substr(key, 1, length(?1)) = ?1 \
                     union select key from stream_entries where substr(key, 1, length(?1)) = ?1 \
                     order by key",
                )?;
                let keys = stmt
                    .query_map([&prefix], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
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
                    buf.extend_from_slice(&row.get::<_, Vec<u8>>(0)?);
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
