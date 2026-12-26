use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Instant;

use tokio_postgres::Row;

use crate::core::search::vector::VectorHit;
use crate::store::port::{EntityVectorHit, StoreError};
use crate::store::postgres::client::Client;
use crate::store::postgres::embeddings::{CHECKED, LABEL};
use crate::store::postgres::vectors::{Packed, Scan, row_packed, top, top_entities};
use crate::store::postgres::{Backend, store_error};

const MAX_BYTES: u64 = 192 * 1024 * 1024;
const ROW_BYTES: usize = 160;
const OVERLAP_US: i64 = 60_000_000;

const STAMP: &str = "select s.revision, e.n, e.at, e.bytes from schema_version s, \
(select count(*) as n, coalesce(sum((extract(epoch from updated_at) * 1000000)::bigint), 0)::text as at, \
coalesce(sum(dims), 0)::bigint * 2 as bytes from memory_embeddings where model_id = $1) e where s.singleton";

static ROWS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select e.node_id, (extract(epoch from e.updated_at) * 1000000)::bigint, n.id is not null, \
case when n.content is null then n.type end, case when n.content is null then {LABEL} end from "
    )
});

static ALL: LazyLock<String> =
    LazyLock::new(|| format!("{}{} where e.model_id = $1", *ROWS, *CHECKED));

static CHANGED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "with changed as materialized (select id from nodes where revision_from > $2 or revision_to > $2 \
union select node_id from memory_embeddings where model_id = $1 and updated_at > 'epoch'::timestamptz + $3::bigint * interval '1 microsecond') \
{}{} where e.model_id = $1 and e.node_id in (select id from changed)",
        *ROWS, *CHECKED
    )
});

const UNITS: &str =
    "select node_id, dims, vec from memory_embeddings where model_id = $1 and node_id = any($2)";

#[derive(PartialEq)]
struct Stamp {
    rev: i64,
    count: i64,
    at: String,
}

#[derive(Clone)]
struct Unit {
    at: i64,
    vec: Option<Packed>,
    entity: Option<(String, String)>,
}

#[derive(Clone, Default)]
pub(super) struct Set(HashMap<String, Unit>);

struct Checked {
    at: Instant,
    stamp: Stamp,
    set: Arc<Set>,
}

#[derive(Default)]
struct Slot {
    cur: tokio::sync::Mutex<Option<Checked>>,
    bytes: AtomicU64,
    used: AtomicU64,
}

pub(super) struct HeldVectors {
    max: u64,
    tick: AtomicU64,
    slots: Mutex<HashMap<(String, String), Arc<Slot>>>,
}

impl Default for HeldVectors {
    fn default() -> Self {
        Self::new(MAX_BYTES)
    }
}

impl HeldVectors {
    fn new(max: u64) -> Self {
        Self {
            max,
            tick: AtomicU64::new(0),
            slots: Mutex::default(),
        }
    }

    fn slot(&self, schema: &str, model_id: &str) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = slots
            .entry((schema.to_owned(), model_id.to_owned()))
            .or_default();
        slot.used
            .store(self.tick.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        Arc::clone(slot)
    }

    fn trim(&self, keep: &Arc<Slot>) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let mut total: u64 = slots
            .values()
            .map(|s| s.bytes.load(Ordering::Relaxed))
            .sum();
        while total > self.max {
            let oldest = slots
                .iter()
                .filter(|(_, s)| !Arc::ptr_eq(s, keep) && s.bytes.load(Ordering::Relaxed) > 0)
                .min_by_key(|(_, s)| s.used.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone());
            let Some(gone) = oldest.and_then(|k| slots.remove(&k)) else {
                return;
            };
            total = total.saturating_sub(gone.bytes.load(Ordering::Relaxed));
        }
    }
}

impl Set {
    fn bytes(&self) -> u64 {
        self.0
            .values()
            .map(|u| (u.vec.as_ref().map_or(0, |v| v.len() * size_of::<i16>()) + ROW_BYTES) as u64)
            .sum()
    }

    fn agrees(&self, stamp: &Stamp) -> bool {
        let at: i128 = self.0.values().map(|u| i128::from(u.at)).sum();
        i64::try_from(self.0.len()) == Ok(stamp.count) && at.to_string() == stamp.at
    }

    async fn read(
        mut self,
        client: &Client,
        model_id: &str,
        rows: &[Row],
    ) -> Result<Self, StoreError> {
        let mut missing: Vec<&str> = Vec::new();
        for row in rows {
            let (id, at): (&str, i64) = (row.get(0), row.get(1));
            let kept = self
                .0
                .get(id)
                .filter(|u| u.at == at)
                .and_then(|u| u.vec.clone())
                .filter(|_| row.get(2));
            if kept.is_none() && row.get(2) {
                missing.push(id);
            }
            let entity = row.get::<_, Option<String>>(3).zip(row.get(4));
            self.0.insert(
                id.to_owned(),
                Unit {
                    at,
                    vec: kept,
                    entity,
                },
            );
        }
        if !missing.is_empty() {
            Scan::stream(client, UNITS, &[&model_id, &missing], |row| {
                if let Some(unit) = self.0.get_mut(row.get::<_, &str>(0)) {
                    unit.vec = row_packed(row, 1, 2);
                }
            })
            .await?;
        }
        Ok(self)
    }

    async fn all(client: &Client, model_id: &str, prev: &Self) -> Result<Self, StoreError> {
        let rows = client
            .query(&ALL, &[&model_id])
            .await
            .map_err(store_error)?;
        let known = rows
            .iter()
            .filter_map(|r| prev.0.get_key_value(r.get::<_, &str>(0)))
            .map(|(id, u)| (id.clone(), u.clone()))
            .collect();
        Self(known).read(client, model_id, &rows).await
    }

    async fn changed(client: &Client, model_id: &str, prev: &Checked) -> Result<Self, StoreError> {
        let last = prev.set.0.values().map(|u| u.at).max().unwrap_or(0);
        let from = last.saturating_sub(OVERLAP_US);
        let rows = client
            .query(&CHANGED, &[&model_id, &prev.stamp.rev, &from])
            .await
            .map_err(store_error)?;
        Self::clone(&prev.set).read(client, model_id, &rows).await
    }

    pub(super) fn cosines(&self, query: &[f32], ids: &[String]) -> Vec<VectorHit> {
        ids.iter()
            .filter_map(|id| {
                let vec = self.0.get(id)?.vec.as_ref()?;
                (vec.len() == query.len()).then(|| VectorHit {
                    id: id.clone(),
                    cosine: vec.dot(query),
                })
            })
            .collect()
    }

    pub(super) fn nearest(&self, query: &[f32], ids: &[String], limit: usize) -> Vec<VectorHit> {
        top(self.cosines(query, ids), limit)
    }

    pub(super) fn entities(&self, query: &[f32], limit: usize) -> Vec<EntityVectorHit> {
        let hits = self
            .0
            .iter()
            .filter_map(|(id, u)| {
                let vec = u.vec.as_ref().filter(|v| v.len() == query.len())?;
                let (kind, label) = u.entity.as_ref()?;
                Some(EntityVectorHit {
                    node_id: id.clone(),
                    cosine: vec.dot(query),
                    kind: kind.clone(),
                    label: label.clone(),
                })
            })
            .collect();
        top_entities(hits, limit)
    }
}

impl Backend {
    pub(super) async fn held_vectors(
        &self,
        model_id: &str,
    ) -> Result<Option<Arc<Set>>, StoreError> {
        if self.in_transaction() {
            return Ok(None);
        }
        let asked = Instant::now();
        let held = &self.pool.held;
        let slot = held.slot(&self.schema, model_id);
        let mut cur = slot.cur.lock().await;
        if let Some(c) = cur.as_ref().filter(|c| c.at > asked) {
            return Ok(Some(Arc::clone(&c.set)));
        }
        let work = self.work_client().await?;
        let client = work.client();
        let at = Instant::now();
        let row = client
            .query_one(STAMP, &[&model_id])
            .await
            .map_err(store_error)?;
        let stamp = Stamp {
            rev: row.get(0),
            count: row.get(1),
            at: row.get(2),
        };
        if u64::try_from(row.get::<_, i64>(3)).unwrap_or(0) > held.max {
            *cur = None;
            slot.bytes.store(0, Ordering::Relaxed);
            return Ok(None);
        }
        if let Some(c) = cur.as_mut().filter(|c| c.stamp == stamp) {
            c.at = at;
            return Ok(Some(Arc::clone(&c.set)));
        }
        let patched = match cur.as_ref().filter(|c| c.stamp.rev <= stamp.rev) {
            Some(prev) => Some(Set::changed(client, model_id, prev).await?),
            None => None,
        };
        let set = match patched.filter(|s| s.agrees(&stamp)) {
            Some(set) => set,
            None => {
                let prev = cur.as_ref().map(|c| Arc::clone(&c.set)).unwrap_or_default();
                Set::all(client, model_id, &prev).await?
            }
        };
        let set = Arc::new(set);
        slot.bytes.store(set.bytes(), Ordering::Relaxed);
        *cur = Some(Checked {
            at,
            stamp,
            set: Arc::clone(&set),
        });
        held.trim(&slot);
        Ok(Some(set))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(held: &HeldVectors, graph: &str, bytes: u64) -> Arc<Slot> {
        let slot = held.slot(graph, "m");
        slot.bytes.store(bytes, Ordering::Relaxed);
        slot
    }

    fn graphs(held: &HeldVectors) -> Vec<String> {
        let slots = held.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names: Vec<String> = slots.keys().map(|(g, _)| g.clone()).collect();
        names.sort();
        names
    }

    #[test]
    fn past_the_limit_the_least_recently_used_graph_is_dropped() {
        let held = HeldVectors::new(100);
        filled(&held, "a", 40);
        filled(&held, "b", 40);
        held.slot("a", "m");
        let c = filled(&held, "c", 40);
        held.trim(&c);
        assert_eq!(graphs(&held), ["a", "c"]);
    }

    #[test]
    fn the_graph_being_read_is_kept_past_the_limit() {
        let held = HeldVectors::new(100);
        let a = filled(&held, "a", 90);
        filled(&held, "b", 90);
        held.trim(&a);
        assert_eq!(graphs(&held), ["a"]);
    }
}
