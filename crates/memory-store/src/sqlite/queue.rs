use rusqlite::types::Value;
use rusqlite::{OptionalExtension as _, Row, TransactionBehavior, params_from_iter};

use super::state::SqliteStateStore;
use crate::ingest_queue::{
    BACKOFF_CAP_MS, Claim, EnqueueError, Enqueued, Failure, Group, IngestQueueStore, Item, NewItem,
    Stats, Status,
};
use crate::port::StoreError;

pub(super) const DDL: &str = "
create table if not exists ingest_queue (
  id integer primary key autoincrement,
  namespace text not null,
  source text not null,
  kind text not null,
  external_id text,
  at text not null,
  session text,
  actor text,
  payload text not null,
  status text not null default 'queued',
  attempts integer not null default 0,
  claimed_by text,
  lease_until_ms integer,
  not_before_ms integer not null default 0,
  last_error text,
  created_ms integer not null,
  updated_ms integer not null);
create unique index if not exists ingest_queue_external
  on ingest_queue(namespace, source, external_id) where external_id is not null;
create index if not exists ingest_queue_claim on ingest_queue(status, namespace, id);
create index if not exists ingest_queue_session on ingest_queue(namespace, session, status);
";

const COLUMNS: &str = "id, namespace, source, kind, external_id, at, session, actor, payload, status, attempts, claimed_by, lease_until_ms, not_before_ms, last_error, created_ms, updated_ms";

fn item_of(row: &Row<'_>) -> rusqlite::Result<Item> {
    let status: String = row.get(9)?;
    Ok(Item {
        id: row.get(0)?,
        namespace: row.get(1)?,
        source: row.get(2)?,
        kind: row.get(3)?,
        external_id: row.get(4)?,
        at: row.get(5)?,
        session: row.get(6)?,
        actor: row.get(7)?,
        payload: row.get(8)?,
        status: Status::parse(&status).unwrap_or(Status::Failed),
        attempts: row.get(10)?,
        claimed_by: row.get(11)?,
        lease_until_ms: row.get(12)?,
        not_before_ms: row.get(13)?,
        last_error: row.get(14)?,
        created_ms: row.get(15)?,
        updated_ms: row.get(16)?,
    })
}

fn in_list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl IngestQueueStore for SqliteStateStore {
    async fn enqueue(
        &self,
        items: &[NewItem],
        max_depth: Option<u64>,
        now_ms: i64,
    ) -> Result<Vec<Enqueued>, EnqueueError> {
        let items = items.to_vec();
        let out = self
            .db()
            .call(move |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if let Some(max) = max_depth {
                    let depth: i64 = tx.query_row(
                        "select count(*) from ingest_queue where status in ('queued', 'claimed')",
                        [],
                        |r| r.get(0),
                    )?;
                    let depth = u64::try_from(depth).unwrap_or(0);
                    if depth + count(items.len()) > max {
                        return Ok(Err((depth, max)));
                    }
                }
                let mut out = Vec::with_capacity(items.len());
                for item in &items {
                    let inserted: Option<i64> = tx
                        .query_row(
                            "insert into ingest_queue(namespace, source, kind, external_id, at, session, actor, payload, status, last_error, claimed_by, lease_until_ms, created_ms, updated_ms) \
                             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13) \
                             on conflict do nothing returning id",
                            rusqlite::params![
                                item.namespace,
                                item.source,
                                item.kind,
                                item.external_id,
                                item.at,
                                item.session,
                                item.actor,
                                item.payload,
                                item.status.as_str(),
                                item.last_error,
                                item.claimed_by,
                                item.lease_until_ms,
                                now_ms
                            ],
                            |r| r.get(0),
                        )
                        .optional()?;
                    out.push(match inserted {
                        Some(id) => Enqueued::Accepted(id),
                        None => {
                            let id: i64 = tx.query_row(
                                "select id from ingest_queue where namespace = ?1 and source = ?2 and external_id = ?3",
                                rusqlite::params![item.namespace, item.source, item.external_id],
                                |r| r.get(0),
                            )?;
                            Enqueued::Duplicate(id)
                        }
                    });
                }
                tx.commit()?;
                Ok(Ok(out))
            })
            .await?;
        out.map_err(|(depth, max)| EnqueueError::Full { depth, max })
    }

    async fn claim(
        &self,
        filter: Claim<'_>,
        limit: usize,
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<Item>, StoreError> {
        let (kind, namespace, session) = (
            filter.kind.map(str::to_owned),
            filter.namespace.map(str::to_owned),
            filter.session.map(str::to_owned),
        );
        let worker = worker.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db()
            .call(move |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut sql = String::from(
                    "select id from ingest_queue where status = 'queued' and not_before_ms <= ?1",
                );
                let mut params: Vec<Value> = vec![Value::Integer(now_ms)];
                for (col, val) in [
                    ("kind", kind),
                    ("namespace", namespace),
                    ("session", session),
                ] {
                    if let Some(v) = val {
                        params.push(Value::Text(v));
                        sql.push_str(&format!(" and {col} = ?{}", params.len()));
                    }
                }
                params.push(Value::Integer(limit));
                sql.push_str(&format!(" order by id limit ?{}", params.len()));
                let ids: Vec<i64> = {
                    let mut st = tx.prepare(&sql)?;
                    st.query_map(params_from_iter(params), |r| r.get(0))?
                        .collect::<Result<_, _>>()?
                };
                if ids.is_empty() {
                    return Ok(Vec::new());
                }
                tx.execute(
                    &format!(
                        "update ingest_queue set status = 'claimed', claimed_by = ?1, lease_until_ms = ?2, updated_ms = ?3 where id in ({})",
                        in_list(&ids)
                    ),
                    rusqlite::params![worker, now_ms + lease_ms, now_ms],
                )?;
                let items = {
                    let mut st = tx.prepare(&format!(
                        "select {COLUMNS} from ingest_queue where id in ({}) order by id",
                        in_list(&ids)
                    ))?;
                    st.query_map([], item_of)?.collect::<Result<Vec<_>, _>>()?
                };
                tx.commit()?;
                Ok(items)
            })
            .await
    }

    async fn claim_ids(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let list = in_list(ids);
        let worker = worker.to_owned();
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    &format!(
                        "update ingest_queue set status = 'claimed', claimed_by = ?1, lease_until_ms = ?2, updated_ms = ?3 where id in ({list}) and status = 'queued'"
                    ),
                    rusqlite::params![worker, now_ms + lease_ms, now_ms],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn groups(
        &self,
        kind: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<Group>, StoreError> {
        let kind = kind.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db()
            .call(move |conn| {
                let mut st = conn.prepare(
                    "select namespace, session, count(*), min(created_ms), max(created_ms) from ingest_queue \
                     where status = 'queued' and kind = ?1 and not_before_ms <= ?2 \
                     group by namespace, session order by min(created_ms) limit ?3",
                )?;
                let rows = st
                    .query_map(rusqlite::params![kind, now_ms, limit], |r| {
                        Ok(Group {
                            namespace: r.get(0)?,
                            session: r.get(1)?,
                            queued: u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                            oldest_ms: r.get(3)?,
                            newest_ms: r.get(4)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    async fn complete(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let list = in_list(ids);
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    &format!(
                        "update ingest_queue set status = 'done', payload = '{{}}', claimed_by = null, lease_until_ms = null, last_error = null, updated_ms = ?1 where id in ({list})"
                    ),
                    [now_ms],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn fail(
        &self,
        ids: &[i64],
        error: &str,
        now_ms: i64,
        max_attempts: u32,
        base_ms: i64,
    ) -> Result<Failure, StoreError> {
        if ids.is_empty() {
            return Ok(Failure::default());
        }
        let list = in_list(ids);
        let error = error.to_owned();
        let max = i64::from(max_attempts);
        self.db()
            .call(move |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let failed = tx.execute(
                    &format!(
                        "update ingest_queue set status = 'failed', attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = ?1, updated_ms = ?2 where id in ({list}) and attempts + 1 >= ?3"
                    ),
                    rusqlite::params![error, now_ms, max],
                )?;
                let retried = tx.execute(
                    &format!(
                        "update ingest_queue set status = 'queued', not_before_ms = ?2 + min(?4, ?5 * (1 << min(attempts, 20))), attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = ?1, updated_ms = ?2 where id in ({list}) and status != 'failed'"
                    ),
                    rusqlite::params![error, now_ms, max, BACKOFF_CAP_MS, base_ms],
                )?;
                tx.commit()?;
                Ok(Failure {
                    retried: count(retried),
                    failed: count(failed),
                })
            })
            .await
    }

    async fn release(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let list = in_list(ids);
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    &format!(
                        "update ingest_queue set status = 'queued', claimed_by = null, lease_until_ms = null, updated_ms = ?1 where id in ({list}) and status = 'claimed'"
                    ),
                    [now_ms],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn extend(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let list = in_list(ids);
        let worker = worker.to_owned();
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    &format!(
                        "update ingest_queue set lease_until_ms = ?1, updated_ms = ?2 where id in ({list}) and status = 'claimed' and claimed_by = ?3"
                    ),
                    rusqlite::params![now_ms + lease_ms, now_ms, worker],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn release_expired(&self, now_ms: i64, max_attempts: u32) -> Result<u64, StoreError> {
        let max = i64::from(max_attempts);
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    "update ingest_queue set status = case when attempts + 1 >= ?2 then 'failed' else 'queued' end, \
                     attempts = attempts + 1, last_error = 'lease expired', claimed_by = null, lease_until_ms = null, updated_ms = ?1 \
                     where status = 'claimed' and lease_until_ms < ?1",
                    rusqlite::params![now_ms, max],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn stats(&self, namespace: Option<&str>) -> Result<Stats, StoreError> {
        let namespace = namespace.map(str::to_owned);
        self.db()
            .call(move |conn| {
                let mut st = conn.prepare(
                    "select status, count(*), min(case when status = 'queued' then created_ms end) from ingest_queue \
                     where (?1 is null or namespace = ?1) group by status",
                )?;
                let mut out = Stats::default();
                let rows = st.query_map([namespace], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                })?;
                for row in rows {
                    let (status, n, oldest) = row?;
                    let n = u64::try_from(n).unwrap_or(0);
                    match Status::parse(&status) {
                        Some(Status::Queued) => {
                            out.queued = n;
                            out.oldest_queued_ms = oldest;
                        }
                        Some(Status::Claimed) => out.claimed = n,
                        Some(Status::Done) => out.done = n,
                        Some(Status::Failed) => out.failed = n,
                        None => {}
                    }
                }
                Ok(out)
            })
            .await
    }

    async fn list(
        &self,
        status: Option<Status>,
        namespace: Option<&str>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Item>, StoreError> {
        let status = status.map(|s| s.as_str().to_owned());
        let namespace = namespace.map(str::to_owned);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db()
            .call(move |conn| {
                let mut st = conn.prepare(&format!(
                    "select {COLUMNS} from ingest_queue where id > ?1 and (?2 is null or status = ?2) and (?3 is null or namespace = ?3) order by id limit ?4"
                ))?;
                let rows = st
                    .query_map(rusqlite::params![after, status, namespace, limit], item_of)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    async fn retry_failed(&self, namespace: Option<&str>, now_ms: i64) -> Result<u64, StoreError> {
        let namespace = namespace.map(str::to_owned);
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    "update ingest_queue set status = 'queued', attempts = 0, not_before_ms = 0, last_error = null, updated_ms = ?1 \
                     where status = 'failed' and (?2 is null or namespace = ?2)",
                    rusqlite::params![now_ms, namespace],
                )?;
                Ok(count(n))
            })
            .await
    }

    async fn purge_done(&self, older_than_ms: i64) -> Result<u64, StoreError> {
        self.db()
            .call(move |conn| {
                let n = conn.execute(
                    "delete from ingest_queue where status = 'done' and updated_ms < ?1",
                    [older_than_ms],
                )?;
                Ok(count(n))
            })
            .await
    }
}
