use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Instant;

use tokio_postgres::Row;

use crate::core::search::vector::VectorHit;
use crate::store::port::{EmbeddingStamp, EntityVectorHit, StoreError};
use crate::store::postgres::client::Client;
use crate::store::postgres::embeddings::{CHECKED, LABEL};
use crate::store::postgres::vectors::{Packed, Scan, row_packed, top, top_entities};
use crate::store::postgres::{Backend, store_error};

const MEGABYTE: u64 = 1024 * 1024;
const DEFAULT_MEGABYTES: u32 = 512;
const ROW_BYTES: usize = 160;
const OVERLAP_US: i64 = 60_000_000;

const STAMP: &str = "select s.identity::text, s.revision, e.revision from schema_version s, embedding_revision e where s.singleton and e.singleton";

const TALLY: &str = "select count(*), coalesce(sum((extract(epoch from updated_at) * 1000000)::bigint), 0)::text, \
coalesce(sum(dims), 0)::bigint * 2 from memory_embeddings where model_id = $1";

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

struct Tally {
    count: i64,
    at: String,
    bytes: u64,
}

impl Tally {
    async fn read(client: &Client, model_id: &str) -> Result<Self, StoreError> {
        let row = client
            .query_one(TALLY, &[&model_id])
            .await
            .map_err(store_error)?;
        Ok(Self {
            count: row.get(0),
            at: row.get(1),
            bytes: u64::try_from(row.get::<_, i64>(2)).unwrap_or(0),
        })
    }
}

async fn read_stamp(client: &Client) -> Result<EmbeddingStamp, StoreError> {
    let row = client.query_one(STAMP, &[]).await.map_err(store_error)?;
    Ok(EmbeddingStamp {
        identity: row.get(0),
        revision: row.get(1),
        vectors: row.get(2),
    })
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
    stamp: EmbeddingStamp,
    set: Option<Arc<Set>>,
}

#[derive(Default)]
struct Slot {
    cur: tokio::sync::Mutex<Option<Checked>>,
    bytes: AtomicU64,
    used: AtomicU64,
}

pub(super) struct HeldVectors {
    max: AtomicU64,
    tick: AtomicU64,
    slots: Mutex<HashMap<(String, String), Arc<Slot>>>,
}

impl Default for HeldVectors {
    fn default() -> Self {
        Self::new(u64::from(DEFAULT_MEGABYTES) * MEGABYTE)
    }
}

impl HeldVectors {
    fn new(max: u64) -> Self {
        Self {
            max: AtomicU64::new(max),
            tick: AtomicU64::new(0),
            slots: Mutex::default(),
        }
    }

    pub(super) fn limit(&self, megabytes: u32) {
        self.max
            .store(u64::from(megabytes) * MEGABYTE, Ordering::Relaxed);
    }

    fn max(&self) -> u64 {
        self.max.load(Ordering::Relaxed)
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
        while total > self.max() {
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

    fn agrees(&self, tally: &Tally) -> bool {
        let at: i128 = self.0.values().map(|u| i128::from(u.at)).sum();
        i64::try_from(self.0.len()) == Ok(tally.count) && at.to_string() == tally.at
    }

    pub(super) fn has_vectors(&self) -> bool {
        self.0.values().any(|u| u.vec.is_some())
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

    async fn changed(
        client: &Client,
        model_id: &str,
        prev: &Self,
        revision: i64,
        vectors_too: bool,
    ) -> Result<Self, StoreError> {
        let from = vectors_too.then(|| {
            let last = prev.0.values().map(|u| u.at).max().unwrap_or(0);
            last.saturating_sub(OVERLAP_US)
        });
        let rows = client
            .query(&CHANGED, &[&model_id, &revision, &from])
            .await
            .map_err(store_error)?;
        prev.clone().read(client, model_id, &rows).await
    }

    async fn after(
        client: &Client,
        model_id: &str,
        stamp: &EmbeddingStamp,
        prev: Option<&Checked>,
        max: u64,
    ) -> Result<Option<Self>, StoreError> {
        let same = prev
            .filter(|c| c.stamp.identity == stamp.identity && c.stamp.revision <= stamp.revision);
        if let Some(c) = same.filter(|c| c.stamp.vectors == stamp.vectors) {
            return match &c.set {
                Some(set) => Self::changed(client, model_id, set, c.stamp.revision, false)
                    .await
                    .map(Some),
                None => Ok(None),
            };
        }
        let tally = Tally::read(client, model_id).await?;
        if tally.bytes > max {
            return Ok(None);
        }
        if let Some((set, c)) = same.and_then(|c| Some((c.set.as_ref()?, c))) {
            let patched = Self::changed(client, model_id, set, c.stamp.revision, true).await?;
            if patched.agrees(&tally) {
                return Ok(Some(patched));
            }
        }
        let known = prev.and_then(|c| c.set.clone()).unwrap_or_default();
        Self::all(client, model_id, &known).await.map(Some)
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
            return Ok(c.set.clone());
        }
        let work = self.work_client().await?;
        let client = work.client();
        let at = Instant::now();
        let stamp = read_stamp(client).await?;
        if let Some(c) = cur.as_mut().filter(|c| c.stamp == stamp) {
            c.at = at;
            return Ok(c.set.clone());
        }
        let set = Set::after(client, model_id, &stamp, cur.as_ref(), held.max())
            .await?
            .map(Arc::new);
        slot.bytes
            .store(set.as_ref().map_or(0, |s| s.bytes()), Ordering::Relaxed);
        *cur = Some(Checked {
            at,
            stamp,
            set: set.clone(),
        });
        held.trim(&slot);
        Ok(set)
    }

    pub(super) async fn embedding_stamp(&self) -> Result<EmbeddingStamp, StoreError> {
        read_stamp(self.work_client().await?.client()).await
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
    fn two_large_graphs_stay_held_when_the_limit_allows_both() {
        let held = HeldVectors::default();
        let bytes = 50_000 * (1536 * 2 + ROW_BYTES as u64);
        filled(&held, "a", bytes);
        let b = filled(&held, "b", bytes);
        held.trim(&b);
        assert_eq!(graphs(&held), ["a", "b"]);
        held.limit(192);
        held.trim(&b);
        assert_eq!(graphs(&held), ["b"]);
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
