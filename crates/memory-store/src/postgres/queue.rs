use tokio_postgres::Row;

use super::state::PostgresStateStore;
use super::store_error;
use crate::ingest_queue::{
    BACKOFF_CAP_MS, Claim, EnqueueError, Enqueued, Failure, Group, IngestQueueStore, Item, NewItem,
    Stats, Status,
};
use crate::port::StoreError;

const COLUMNS: &str = "id, namespace, source, kind, external_id, at, session, actor, payload, status, attempts, claimed_by, lease_until_ms, not_before_ms, last_error, created_ms, updated_ms";

fn item_of(row: &Row) -> Item {
    let status: String = row.get(9);
    Item {
        id: row.get(0),
        namespace: row.get(1),
        source: row.get(2),
        kind: row.get(3),
        external_id: row.get(4),
        at: row.get(5),
        session: row.get(6),
        actor: row.get(7),
        payload: row.get(8),
        status: Status::parse(&status).unwrap_or(Status::Failed),
        attempts: row.get(10),
        claimed_by: row.get(11),
        lease_until_ms: row.get(12),
        not_before_ms: row.get(13),
        last_error: row.get(14),
        created_ms: row.get(15),
        updated_ms: row.get(16),
    }
}

fn unsigned(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

impl IngestQueueStore for PostgresStateStore {
    async fn enqueue(
        &self,
        items: &[NewItem],
        max_depth: Option<u64>,
        now_ms: i64,
    ) -> Result<Vec<Enqueued>, EnqueueError> {
        let work = self.backend().work_client().await?;
        let client = work.client();
        if let Some(max) = max_depth {
            let row = client
                .query_one(
                    "select count(*) from ingest_queue where status in ('queued', 'claimed')",
                    &[],
                )
                .await
                .map_err(store_error)?;
            let depth = unsigned(row.get(0));
            if depth + u64::try_from(items.len()).unwrap_or(u64::MAX) > max {
                return Err(EnqueueError::Full { depth, max });
            }
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let status = item.status.as_str();
            let inserted = client
                .query_opt(
                    "insert into ingest_queue(namespace, source, kind, external_id, at, session, actor, payload, status, last_error, claimed_by, lease_until_ms, created_ms, updated_ms) \
                     values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) \
                     on conflict do nothing returning id",
                    &[
                        &item.namespace,
                        &item.source,
                        &item.kind,
                        &item.external_id,
                        &item.at,
                        &item.session,
                        &item.actor,
                        &item.payload,
                        &status,
                        &item.last_error,
                        &item.claimed_by,
                        &item.lease_until_ms,
                        &now_ms,
                    ],
                )
                .await
                .map_err(store_error)?;
            out.push(match inserted {
                Some(row) => Enqueued::Accepted(row.get(0)),
                None => {
                    let row = client
                        .query_one(
                            "select id from ingest_queue where namespace = $1 and source = $2 and external_id = $3",
                            &[&item.namespace, &item.source, &item.external_id],
                        )
                        .await
                        .map_err(store_error)?;
                    Enqueued::Duplicate(row.get(0))
                }
            });
        }
        Ok(out)
    }

    async fn claim(
        &self,
        filter: Claim<'_>,
        limit: usize,
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<Item>, StoreError> {
        let work = self.backend().work_client().await?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let until = now_ms + lease_ms;
        let rows = work
            .client()
            .query(
                &format!(
                    "with picked as (select id from ingest_queue \
                     where status = 'queued' and not_before_ms <= $1 \
                     and ($4::text is null or kind = $4) \
                     and ($5::text is null or namespace = $5) \
                     and ($6::text is null or session = $6) \
                     order by id limit $7 for update skip locked) \
                     update ingest_queue q set status = 'claimed', claimed_by = $2, lease_until_ms = $3, updated_ms = $1 \
                     from picked where q.id = picked.id returning {}",
                    COLUMNS
                        .split(", ")
                        .map(|c| format!("q.{c}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &[
                    &now_ms,
                    &worker,
                    &until,
                    &filter.kind,
                    &filter.namespace,
                    &filter.session,
                    &limit,
                ],
            )
            .await
            .map_err(store_error)?;
        let mut items: Vec<Item> = rows.iter().map(item_of).collect();
        items.sort_by_key(|i| i.id);
        Ok(items)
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
        let work = self.backend().work_client().await?;
        let until = now_ms + lease_ms;
        work.client()
            .execute(
                "update ingest_queue set status = 'claimed', claimed_by = $2, lease_until_ms = $3, updated_ms = $4 where id = any($1) and status = 'queued'",
                &[&ids, &worker, &until, &now_ms],
            )
            .await
            .map_err(store_error)
    }

    async fn groups(
        &self,
        kind: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<Group>, StoreError> {
        let work = self.backend().work_client().await?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = work
            .client()
            .query(
                "select namespace, session, count(*), min(created_ms), max(created_ms) from ingest_queue \
                 where status = 'queued' and kind = $1 and not_before_ms <= $2 \
                 group by namespace, session order by min(created_ms) limit $3",
                &[&kind, &now_ms, &limit],
            )
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|r| Group {
                namespace: r.get(0),
                session: r.get(1),
                queued: unsigned(r.get(2)),
                oldest_ms: r.get(3),
                newest_ms: r.get(4),
            })
            .collect())
    }

    async fn complete(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let work = self.backend().work_client().await?;
        let n = work
            .client()
            .execute(
                "update ingest_queue set status = 'done', payload = '{}', claimed_by = null, lease_until_ms = null, last_error = null, updated_ms = $2 where id = any($1)",
                &[&ids, &now_ms],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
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
        let work = self.backend().work_client().await?;
        let max = i64::from(max_attempts);
        let failed = work
            .client()
            .execute(
                "update ingest_queue set status = 'failed', attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = $2, updated_ms = $3 where id = any($1) and attempts + 1 >= $4",
                &[&ids, &error, &now_ms, &max],
            )
            .await
            .map_err(store_error)?;
        let retried = work
            .client()
            .execute(
                "update ingest_queue set status = 'queued', not_before_ms = $3 + least($5::bigint, $6::bigint * power(2, least(attempts, 20))::bigint), attempts = attempts + 1, claimed_by = null, lease_until_ms = null, last_error = $2, updated_ms = $3 where id = any($1) and status in ('queued', 'claimed') and attempts + 1 < $4",
                &[&ids, &error, &now_ms, &max, &BACKOFF_CAP_MS, &base_ms],
            )
            .await
            .map_err(store_error)?;
        Ok(Failure { retried, failed })
    }

    async fn release(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let work = self.backend().work_client().await?;
        let n = work
            .client()
            .execute(
                "update ingest_queue set status = 'queued', claimed_by = null, lease_until_ms = null, updated_ms = $2 where id = any($1) and status = 'claimed'",
                &[&ids, &now_ms],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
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
        let work = self.backend().work_client().await?;
        let until = now_ms + lease_ms;
        let n = work
            .client()
            .execute(
                "update ingest_queue set lease_until_ms = $2, updated_ms = $3 where id = any($1) and status = 'claimed' and claimed_by = $4",
                &[&ids, &until, &now_ms, &worker],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
    }

    async fn release_expired(&self, now_ms: i64, max_attempts: u32) -> Result<u64, StoreError> {
        let work = self.backend().work_client().await?;
        let max = i64::from(max_attempts);
        let n = work
            .client()
            .execute(
                "update ingest_queue set status = case when attempts + 1 >= $2 then 'failed' else 'queued' end, \
                 attempts = attempts + 1, last_error = 'lease expired', claimed_by = null, lease_until_ms = null, updated_ms = $1 \
                 where status = 'claimed' and lease_until_ms < $1",
                &[&now_ms, &max],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
    }

    async fn stats(&self, namespace: Option<&str>) -> Result<Stats, StoreError> {
        let work = self.backend().work_client().await?;
        let rows = work
            .client()
            .query(
                "select status, count(*), min(case when status = 'queued' then created_ms end) from ingest_queue \
                 where ($1::text is null or namespace = $1) group by status",
                &[&namespace],
            )
            .await
            .map_err(store_error)?;
        let mut out = Stats::default();
        for row in &rows {
            let status: String = row.get(0);
            let n = unsigned(row.get(1));
            match Status::parse(&status) {
                Some(Status::Queued) => {
                    out.queued = n;
                    out.oldest_queued_ms = row.get(2);
                }
                Some(Status::Claimed) => out.claimed = n,
                Some(Status::Done) => out.done = n,
                Some(Status::Failed) => out.failed = n,
                None => {}
            }
        }
        Ok(out)
    }

    async fn list(
        &self,
        status: Option<Status>,
        namespace: Option<&str>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Item>, StoreError> {
        let work = self.backend().work_client().await?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let status = status.map(Status::as_str);
        let rows = work
            .client()
            .query(
                &format!(
                    "select {COLUMNS} from ingest_queue where id > $1 and ($2::text is null or status = $2) and ($3::text is null or namespace = $3) order by id limit $4"
                ),
                &[&after, &status, &namespace, &limit],
            )
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(item_of).collect())
    }

    async fn retry_failed(&self, namespace: Option<&str>, now_ms: i64) -> Result<u64, StoreError> {
        let work = self.backend().work_client().await?;
        let n = work
            .client()
            .execute(
                "update ingest_queue set status = 'queued', attempts = 0, not_before_ms = 0, last_error = null, updated_ms = $1 \
                 where status = 'failed' and ($2::text is null or namespace = $2)",
                &[&now_ms, &namespace],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
    }

    async fn purge_done(&self, older_than_ms: i64) -> Result<u64, StoreError> {
        let work = self.backend().work_client().await?;
        let n = work
            .client()
            .execute(
                "delete from ingest_queue where status = 'done' and updated_ms < $1",
                &[&older_than_ms],
            )
            .await
            .map_err(store_error)?;
        Ok(n)
    }
}
