use super::state::PostgresStateStore;
use super::store_error;
use crate::store::ingest_queue::{
    EnqueueError, Enqueued, IngestQueueStore, NewItem, Stats, Status,
};
use crate::store::port::StoreError;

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
                    "insert into ingest_queue(source, kind, external_id, at, session, actor, payload, status, last_error, claimed_by, lease_until_ms, created_ms, updated_ms) \
                     values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12) \
                     on conflict do nothing returning id",
                    &[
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
                            "select id from ingest_queue where source = $1 and external_id = $2",
                            &[&item.source, &item.external_id],
                        )
                        .await
                        .map_err(store_error)?;
                    Enqueued::Duplicate(row.get(0))
                }
            });
        }
        Ok(out)
    }

    async fn stats(&self) -> Result<Stats, StoreError> {
        let work = self.backend().work_client().await?;
        let rows = work
            .client()
            .query(
                "select status, count(*), min(case when status = 'queued' then created_ms end) from ingest_queue group by status",
                &[],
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
}
