use std::sync::PoisonError;
use std::time::{Duration, Instant};

use crate::core::content_hash::sha256_hex;
use crate::store::port::StoreError;
use crate::store::postgres::{Backend, store_error};

const SELECT: &str = "select body from idempotency where key = $1";
const UPSERT: &str = "insert into idempotency(key, body) values ($1, $2) on conflict(key) do update set body = excluded.body";
const PRUNE: &str = "delete from idempotency where created_at < now() - make_interval(days => $1)";
pub(crate) const IDEMPOTENCY_RETENTION_DAYS: i32 = 30;
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

impl Backend {
    pub(crate) async fn idem_get(&self, fp: &str) -> Result<Option<String>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(SELECT, &[&sha256_hex(fp)])
            .await
            .map_err(store_error)?;
        Ok(rows.first().map(|r| r.get(0)))
    }

    pub(crate) async fn idem_put(&self, fp: &str, body: &str) -> Result<(), StoreError> {
        self.work_client()
            .await?
            .client()
            .execute(UPSERT, &[&sha256_hex(fp), &body])
            .await
            .map_err(store_error)?;
        if self.idem_prune_due(Instant::now()) {
            let _ = self.idem_prune(IDEMPOTENCY_RETENTION_DAYS).await;
        }
        Ok(())
    }

    pub(crate) async fn idem_prune(&self, days: i32) -> Result<u64, StoreError> {
        self.work_client()
            .await?
            .client()
            .execute(PRUNE, &[&days])
            .await
            .map_err(store_error)
    }

    fn idem_prune_due(&self, now: Instant) -> bool {
        let mut last = self
            .idem_pruned
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|at| now.saturating_duration_since(at) < PRUNE_EVERY) {
            return false;
        }
        *last = Some(now);
        true
    }
}
