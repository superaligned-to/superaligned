use std::future::Future;
use std::sync::Arc;

use tokio_postgres::Client;

use super::{Backend, INSERT_DOCUMENT, store_error};
use crate::port::{LockFailed, StateStore, StateStoreKind, StoreError, TailRead, resource_key};

const READ_BODIES: &str = "select string_agg(body, ''::bytea order by sequence) as body from (
  select 0::bigint as sequence, body from documents where key = $1
  union all select sequence, body from stream_entries where key = $1
) bodies";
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

/// The `StateStore` half. `read_tail` scans the stream backwards so a log
/// reader fetches only the rows its window needs; Node reads whole.
#[derive(Clone)]
pub struct PostgresStateStore {
    backend: Arc<Backend>,
}

impl PostgresStateStore {
    pub(super) fn new(backend: Arc<Backend>) -> Self {
        Self { backend }
    }

    pub(super) fn backend(&self) -> &Arc<Backend> {
        &self.backend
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
            .filter(|k| !crate::renames::is_marker(k))
            .collect())
    }

    fn has_stream_seek(&self) -> bool {
        true
    }

    async fn stream_bounds(&self, key: &str) -> Result<Option<(i64, i64)>, StoreError> {
        resource_key(key)?;
        let client = self.backend.work_client().await?;
        let doc = client
            .client()
            .query_opt("select 1 from documents where key = $1", &[&key])
            .await
            .map_err(store_error)?;
        let row = client
            .client()
            .query_one(
                "select min(sequence), max(sequence) from stream_entries where key = $1",
                &[&key],
            )
            .await
            .map_err(store_error)?;
        let (lo, hi): (Option<i64>, Option<i64>) = (row.get(0), row.get(1));
        Ok(match (doc, lo, hi) {
            (Some(_), _, hi) => Some((0, hi.unwrap_or(0))),
            (None, Some(lo), Some(hi)) => Some((lo, hi)),
            _ => None,
        })
    }

    async fn stream_seek(
        &self,
        key: &str,
        from: i64,
        limit: usize,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        resource_key(key)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let client = self.backend.work_client().await?;
        let mut out = Vec::new();
        if from <= 0 {
            let doc = client
                .client()
                .query_opt("select body from documents where key = $1", &[&key])
                .await
                .map_err(store_error)?;
            if let Some(row) = doc {
                let bytes: Vec<u8> = row.get(0);
                out.push((0, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
        let room = limit.saturating_sub(i64::try_from(out.len()).unwrap_or(0));
        let rows = client
            .client()
            .query(
                "select sequence, body from stream_entries where key = $1 and sequence >= $2 order by sequence limit $3",
                &[&key, &from, &room],
            )
            .await
            .map_err(store_error)?;
        for row in rows {
            let bytes: Vec<u8> = row.get(1);
            out.push((row.get(0), String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(out)
    }

    async fn stream_count(&self, key: &str) -> Result<u64, StoreError> {
        resource_key(key)?;
        let client = self.backend.work_client().await?;
        let row = client
            .client()
            .query_one(
                "select count(*) from stream_entries where key = $1",
                &[&key],
            )
            .await
            .map_err(store_error)?;
        Ok(u64::try_from(row.get::<_, i64>(0)).unwrap_or(0))
    }

    async fn stream_nth(&self, key: &str, n: u64) -> Result<Option<i64>, StoreError> {
        resource_key(key)?;
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        let client = self.backend.work_client().await?;
        let row = client
            .client()
            .query_opt(
                "select sequence from stream_entries where key = $1 order by sequence offset $2 limit 1",
                &[&key, &n],
            )
            .await
            .map_err(store_error)?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn stream_replace_many(
        &self,
        key: &str,
        entries: &[(i64, String)],
    ) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        let seqs: Vec<i64> = entries.iter().map(|(s, _)| *s).collect();
        let bodies: Vec<Vec<u8>> = entries.iter().map(|(_, b)| b.as_bytes().to_vec()).collect();
        self.backend
            .mutate_state(key, |client| async move {
                client
                    .execute(
                        "update stream_entries s set body = v.body from unnest($2::bigint[], $3::bytea[]) as v(sequence, body) \
                         where s.key = $1 and s.sequence = v.sequence and octet_length(v.body) > 0",
                        &[&key, &seqs, &bodies],
                    )
                    .await
                    .map_err(store_error)?;
                client
                    .execute(
                        "delete from stream_entries s using unnest($2::bigint[], $3::bytea[]) as v(sequence, body) \
                         where s.key = $1 and s.sequence = v.sequence and octet_length(v.body) = 0",
                        &[&key, &seqs, &bodies],
                    )
                    .await
                    .map_err(store_error)?;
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
        let want = bytes.max(1);
        let client = self.backend.work_client().await?;
        let mut parts: Vec<Vec<u8>> = Vec::new();
        let mut acc = 0usize;
        let mut last = i64::MAX;
        let mut more_stream = false;
        'pages: loop {
            let rows = client
                .client()
                .query(
                    "select sequence, body from stream_entries where key = $1 and sequence < $2 order by sequence desc limit 256",
                    &[&key, &last],
                )
                .await
                .map_err(store_error)?;
            let full = rows.len() == 256;
            for row in &rows {
                last = row.get(0);
                let part: Vec<u8> = row.get(1);
                acc += part.len();
                parts.push(part);
                if acc >= want {
                    more_stream = client
                        .client()
                        .query_opt(
                            "select 1 from stream_entries where key = $1 and sequence < $2 limit 1",
                            &[&key, &last],
                        )
                        .await
                        .map_err(store_error)?
                        .is_some();
                    break 'pages;
                }
            }
            if !full {
                break;
            }
        }
        let doc = client
            .client()
            .query_opt("select body from documents where key = $1", &[&key])
            .await
            .map_err(store_error)?;
        if parts.is_empty() && doc.is_none() {
            return Ok(None);
        }
        let mut older = more_stream;
        if let Some(row) = doc {
            if !more_stream && acc < want {
                parts.push(row.get::<_, Vec<u8>>(0));
            } else {
                older = true;
            }
        }
        Ok(Some(crate::port::tail_of_parts(&parts, want, older)))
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
