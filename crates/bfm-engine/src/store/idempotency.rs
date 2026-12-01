use crate::core::content_hash::sha256_hex;
use crate::store::port::StoreError;
use crate::store::postgres::{Backend, store_error};

const SELECT: &str = "select body from idempotency where key = $1";
const UPSERT: &str = "insert into idempotency(key, body) values ($1, $2) on conflict(key) do update set body = excluded.body";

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
        Ok(())
    }
}
