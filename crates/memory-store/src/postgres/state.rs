use std::future::Future;
use std::sync::Arc;

use tokio_postgres::Client;

use super::{Backend, INSERT_DOCUMENT, store_error};
use crate::port::{LockFailed, StateStore, StateStoreKind, StoreError, TailRead, resource_key};

const READ_BODIES: &str = "select string_agg(body, ''::bytea order by sequence) as body from (
  select 0::bigint as sequence, body from documents where key = $1
  union all select sequence, body from stream_entries where key = $1
) bodies";
const READ_TAIL: &str = "select body, total from (
  select sequence, body,
    sum(octet_length(body)) over (order by sequence desc rows unbounded preceding) as acc,
    sum(octet_length(body)) over () as total
  from (select 0::bigint as sequence, body from documents where key = $1
        union all select sequence, body from stream_entries where key = $1) bodies
) tail where acc - octet_length(body) < $2 order by sequence";
// Streams hold millions of rows over a few hundred keys: walk the distinct keys
// down the (key, sequence) index instead of deduplicating every row.
const LIST_KEYS: &str = "with recursive streams(key) as (
  (select key from stream_entries order by key limit 1)
  union all
  select (select s.key from stream_entries s where s.key > streams.key order by s.key limit 1)
  from streams where streams.key is not null
)
select key from documents where starts_with(key, $1)
  union select key from streams where key is not null and starts_with(key, $1) order by key";
const DELETE_DOCUMENT: &str = "delete from documents where key = $1";
const DELETE_STREAM: &str = "delete from stream_entries where key = $1";
const APPEND_STREAM: &str = "insert into stream_entries(key, body) values ($1, $2)";

impl Backend {
    async fn read_bodies(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(READ_BODIES, &[&key])
            .await
            .map_err(store_error)?;
        // `string_agg` over no rows is NULL, which is how an absent resource
        // reads as `None`; a row with an empty body is an empty `Some`.
        Ok(rows
            .first()
            .and_then(|row| row.get::<_, Option<Vec<u8>>>(0)))
    }

    pub(super) async fn mutate_state<F, Fut>(&self, key: &str, work: F) -> Result<(), StoreError>
    where
        F: FnOnce(Arc<Client>) -> Fut + Send,
        Fut: Future<Output = Result<(), StoreError>> + Send,
    {
        resource_key(key)?;
        let lock_key = format!("state:{key}");
        let projection = key.ends_with("/aliases.jsonl");
        self.locked_transaction(&lock_key, || async {
            let client = self.active_client()?;
            work(client).await?;
            self.mark_dirty(projection);
            Ok(())
        })
        .await
    }
}

/// The `StateStore` half. `read_tail` scans the stream backwards so a queue
/// reader fetches only the rows its window needs; Node reads whole.
#[derive(Clone)]
pub struct PostgresStateStore {
    backend: Arc<Backend>,
}

impl PostgresStateStore {
    pub(super) fn new(backend: Arc<Backend>) -> Self {
        Self { backend }
    }

    /// The installation identity a revision is prefixed with.
    #[must_use]
    pub fn identity(&self) -> &str {
        &self.backend.identity
    }

    /// `withLock`, fallible: an `Err` from the work rolls the transaction
    /// back and surfaces, which is the Node promise rejection. The trait
    /// method keeps its infallible shape and cannot express this.
    pub async fn with_lock_result<T, F, Fut>(&self, key: &str, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        resource_key(key)?;
        let lock_key = format!("state:{key}");
        self.backend.locked_transaction(&lock_key, work).await
    }
}

impl StateStore for PostgresStateStore {
    fn kind(&self) -> StateStoreKind {
        StateStoreKind::Postgres
    }

    async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        resource_key(key)?;
        let body = self.backend.read_bodies(key).await?;
        Ok(body.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                let body = body.as_bytes().to_vec();
                client
                    .execute(DELETE_STREAM, &[&key])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(INSERT_DOCUMENT, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                let body = body.as_bytes().to_vec();
                client
                    .execute(APPEND_STREAM, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn remove(&self, key: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                client
                    .execute(DELETE_DOCUMENT, &[&key])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(DELETE_STREAM, &[&key])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        if !prefix.is_empty() {
            let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
            resource_key(trimmed)?;
        }
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(LIST_KEYS, &[&prefix])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| row.get::<_, String>(0))
            .filter(|k| k != crate::renames::MARKER)
            .collect())
    }

    fn has_read_tail(&self) -> bool {
        true
    }

    async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        if resource_key(key).is_err() {
            return Ok(None);
        }
        let want = bytes.max(1);
        let n = i64::try_from(want).unwrap_or(i64::MAX);
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(READ_TAIL, &[&key, &n])
            .await
            .map_err(store_error)?;
        let Some(last) = rows.last() else {
            return Ok(None);
        };
        let total: i64 = last.get(1);
        let buf: Vec<u8> = rows
            .iter()
            .flat_map(|row| row.get::<_, Vec<u8>>(0))
            .collect();
        Ok(Some(crate::port::tail_of(&buf, want, total)))
    }

    async fn revision(&self) -> Result<String, StoreError> {
        self.backend.read_revision(false).await
    }

    async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        Ok(Some(self.backend.read_revision(true).await?))
    }

    async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send + LockFailed,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        if let Err(error) = resource_key(key) {
            return T::lock_failed(error);
        }
        let lock_key = format!("state:{key}");
        self.backend
            .locked_transaction(&lock_key, || async { Ok(work().await) })
            .await
            .unwrap_or_else(T::lock_failed)
    }

    async fn close(&self) -> Result<(), StoreError> {
        self.backend.close().await
    }
}
