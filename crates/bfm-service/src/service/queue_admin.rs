//! Admin reads over the ingest queue.

use bfm_core::access::{Lifecycle, Permit, Read};
use bfm_core::namespaces::NAMESPACE;
use bfm_core::temporal::iso_instant;
use bfm_store::ingest_queue::{IngestQueueStore, Item, Stats, Status};
use bfm_store::port::StorageLike;
use bfm_store::queue_any::queue_store;
use serde_json::Value;

use crate::admin::eff::{n, obj, s};
use crate::audit::{AuditEntry, append_audit_strict};
use crate::fault::Fault;

use super::MemoryService;

pub(crate) const WORKERS: usize = 4;
pub(crate) const MAX_ATTEMPTS: u32 = 8;
pub(crate) const LEASE_SECS: u32 = 300;

const PAGE_DEFAULT: usize = 100;
const PAGE_MAX: usize = 1000;

#[derive(Clone, Debug, Default)]
pub struct IngestQueueIn {
    pub status: Option<String>,
    pub after: Option<String>,
    pub limit: Option<f64>,
}

fn item_json(item: &Item) -> Value {
    let at = |ms: i64| s(iso_instant(ms as f64).unwrap_or_default());
    let mut out = vec![
        ("id", n(item.id as f64)),
        ("namespace", s(NAMESPACE)),
        ("source", s(&item.source)),
        ("kind", s(&item.kind)),
        ("status", s(item.status.as_str())),
        ("attempts", n(item.attempts as f64)),
        ("at", s(&item.at)),
        ("createdAt", at(item.created_ms)),
        ("updatedAt", at(item.updated_ms)),
    ];
    if let Some(v) = &item.session {
        out.push(("session", s(v)));
    }
    if let Some(v) = &item.external_id {
        out.push(("externalId", s(v)));
    }
    if let Some(v) = &item.last_error {
        out.push(("error", s(v)));
    }
    if item.status == Status::Queued && item.not_before_ms > item.created_ms {
        out.push(("notBefore", at(item.not_before_ms)));
    }
    obj(out)
}

fn stats_json(st: &Stats, now_ms: i64) -> Value {
    obj(vec![
        ("queued", n(st.queued as f64)),
        ("claimed", n(st.claimed as f64)),
        ("failed", n(st.failed as f64)),
        ("done", n(st.done as f64)),
        (
            "oldestQueuedAgeMs",
            st.oldest_queued_ms
                .map_or(Value::Null, |ms| n((now_ms - ms).max(0) as f64)),
        ),
    ])
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn queue_health(&self) -> Value {
        let Ok(store) = queue_store(&self.data_dir) else {
            return Value::Null;
        };
        match store.stats().await {
            Ok(st) => stats_json(&st, self.now_ms()),
            Err(_) => Value::Null,
        }
    }

    pub async fn publish_queue_gauges(&self) {
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        let Ok(st) = store.stats().await else {
            return;
        };
        let age = st
            .oldest_queued_ms
            .map_or(0.0, |ms| (self.now_ms() - ms).max(0) as f64 / 1000.0);
        bfm_core::metrics::set("bfm_ingest_queue_depth", &[], st.queued as f64);
        bfm_core::metrics::set("bfm_ingest_queue_oldest_queued_age_seconds", &[], age);
    }

    pub async fn ingest_queue_stats(&self, _p: Permit<'_, Read>) -> Result<Value, Fault> {
        let store = queue_store(&self.data_dir)?;
        let total = store.stats().await?;
        let now = self.now_ms();
        Ok(obj(vec![
            ("queue", stats_json(&total, now)),
            (
                "limits",
                obj(vec![
                    ("maxDepth", n(f64::from(self.cfg.ingest_queue_max_depth))),
                    ("workers", n(WORKERS as f64)),
                    ("maxAttempts", n(f64::from(MAX_ATTEMPTS))),
                    ("leaseSecs", n(f64::from(LEASE_SECS))),
                ]),
            ),
        ]))
    }

    pub async fn ingest_queue_items(
        &self,
        _p: Permit<'_, Read>,
        req: &IngestQueueIn,
    ) -> Result<Value, Fault> {
        let status = match req.status.as_deref() {
            None => None,
            Some(v) => Some(Status::parse(v).ok_or_else(|| {
                Fault::bad_request("status must be queued, claimed, done or failed")
            })?),
        };
        let after = match req.after.as_deref() {
            None => 0,
            Some(v) => v
                .parse::<i64>()
                .map_err(|_| Fault::bad_request("after must be an item id"))?,
        };
        let limit = match req.limit {
            None => PAGE_DEFAULT,
            Some(v) if v >= 1.0 && v.fract() == 0.0 => (v as usize).min(PAGE_MAX),
            Some(_) => {
                return Err(Fault::bad_request(
                    "limit must be a whole number, at least 1",
                ));
            }
        };
        let store = queue_store(&self.data_dir)?;
        let items: Vec<Item> = IngestQueueStore::list(&*store, status, after, limit).await?;
        let next = (items.len() == limit)
            .then(|| items.last().map(|i| s(i.id.to_string())))
            .flatten()
            .unwrap_or(Value::Null);
        Ok(obj(vec![
            ("items", Value::Array(items.iter().map(item_json).collect())),
            ("nextCursor", next),
        ]))
    }

    pub async fn ingest_queue_retry(&self, p: Permit<'_, Lifecycle>) -> Result<Value, Fault> {
        let store = queue_store(&self.data_dir)?;
        let retried = store.retry_failed(self.now_ms()).await?;
        append_audit_strict(
            &self.cfg.data_dir,
            &AuditEntry {
                at: self.now(),
                actor: p.actor().clone(),
                graph: p.graph().as_str().to_owned(),
                key: "ingest_queue.retry".to_owned(),
                from: Value::Null,
                to: serde_json::json!({ "retried": retried }),
            },
        )
        .await?;
        Ok(obj(vec![("retried", n(retried as f64))]))
    }
}
