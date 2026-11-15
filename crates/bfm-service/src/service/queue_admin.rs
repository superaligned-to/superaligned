use bfm_core::access::AccessContext;
use bfm_core::js_json::JsonValue;
use bfm_core::temporal::iso_instant;
use bfm_store::ingest_queue::{IngestQueueStore, Item, Stats, Status};
use bfm_store::port::StorageLike;
use bfm_store::queue_any::queue_store;

use crate::admin::eff::{n, obj, s};
use crate::fault::Fault;

use super::MemoryService;

const PAGE_DEFAULT: usize = 100;
const PAGE_MAX: usize = 1000;

#[derive(Clone, Debug, Default)]
pub struct IngestQueueIn {
    pub status: Option<String>,
    pub after: Option<String>,
    pub limit: Option<f64>,
}

fn item_json(item: &Item) -> JsonValue {
    let at = |ms: i64| s(iso_instant(ms as f64).unwrap_or_default());
    let mut out = vec![
        ("id", n(item.id as f64)),
        ("namespace", s(&item.namespace)),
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

fn stats_json(st: &Stats, now_ms: i64) -> JsonValue {
    obj(vec![
        ("queued", n(st.queued as f64)),
        ("claimed", n(st.claimed as f64)),
        ("failed", n(st.failed as f64)),
        ("done", n(st.done as f64)),
        (
            "oldestQueuedAgeMs",
            st.oldest_queued_ms
                .map_or(JsonValue::Null, |ms| n((now_ms - ms).max(0) as f64)),
        ),
    ])
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn queue_health(&self, namespace: &str) -> JsonValue {
        let Ok(store) = queue_store(&self.data_dir) else {
            return JsonValue::Null;
        };
        match store.stats(Some(namespace)).await {
            Ok(st) => stats_json(&st, self.now_ms()),
            Err(_) => JsonValue::Null,
        }
    }

    pub async fn publish_queue_gauges(&self) {
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        let Ok(st) = store.stats(None).await else {
            return;
        };
        let age = st
            .oldest_queued_ms
            .map_or(0.0, |ms| (self.now_ms() - ms).max(0) as f64 / 1000.0);
        bfm_core::metrics::set("bfm_ingest_queue_depth", &[], st.queued as f64);
        bfm_core::metrics::set("bfm_ingest_queue_oldest_queued_age_seconds", &[], age);
    }

    pub async fn ingest_queue_stats(&self, access: &AccessContext<'_>) -> Result<JsonValue, Fault> {
        let store = queue_store(&self.data_dir)?;
        let mut total = Stats::default();
        for ns in access.read_namespaces {
            let st = store.stats(Some(ns)).await?;
            total.queued += st.queued;
            total.claimed += st.claimed;
            total.failed += st.failed;
            total.done += st.done;
            total.oldest_queued_ms = match (total.oldest_queued_ms, st.oldest_queued_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        let now = self.now_ms();
        Ok(obj(vec![
            ("namespaces", n(access.read_namespaces.len() as f64)),
            ("queue", stats_json(&total, now)),
            (
                "limits",
                obj(vec![
                    ("maxDepth", n(f64::from(self.cfg.ingest_queue_max_depth))),
                    ("workers", n(f64::from(self.cfg.ingest_queue_workers))),
                    (
                        "maxAttempts",
                        n(f64::from(self.cfg.ingest_queue_max_attempts)),
                    ),
                    ("leaseSecs", n(f64::from(self.cfg.ingest_queue_lease_secs))),
                ]),
            ),
        ]))
    }

    pub async fn ingest_queue_items(
        &self,
        access: &AccessContext<'_>,
        req: &IngestQueueIn,
    ) -> Result<JsonValue, Fault> {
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
        let mut items: Vec<Item> = Vec::new();
        for ns in access.read_namespaces {
            items.extend(IngestQueueStore::list(&*store, status, Some(ns), after, limit).await?);
        }
        items.sort_by_key(|i| i.id);
        items.truncate(limit);
        let next = (items.len() == limit)
            .then(|| items.last().map(|i| s(i.id.to_string())))
            .flatten()
            .unwrap_or(JsonValue::Null);
        Ok(obj(vec![
            (
                "items",
                JsonValue::Array(items.iter().map(item_json).collect()),
            ),
            ("nextCursor", next),
        ]))
    }

    pub async fn ingest_queue_retry(&self, access: &AccessContext<'_>) -> Result<JsonValue, Fault> {
        let store = queue_store(&self.data_dir)?;
        let retried = store
            .retry_failed(Some(access.write_namespace), self.now_ms())
            .await?;
        Ok(obj(vec![("retried", n(retried as f64))]))
    }
}
