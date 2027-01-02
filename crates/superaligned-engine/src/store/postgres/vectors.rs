use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use tokio_postgres::Row;

use crate::core::search::vector::{VectorHit, decode_unit_f16_le};
use crate::store::port::{EntityVectorHit, StoreError};
use crate::store::postgres::client::{Client, Param};
use crate::store::postgres::embeddings::{CURRENT, LABEL, SCAN_ENTITIES, SCAN_IDS};
use crate::store::postgres::store_error;
use crate::store::schema;

const SYNC_BATCH_MAX: usize = 256;
const UNSYNCED: &str = "select node_id, model_id, dims, vec, (extract(epoch from updated_at) * 1000000)::bigint \
from memory_embeddings where (emb is null or emb_at is distinct from updated_at) \
and (cardinality($2::text[]) = 0 or node_id = any($2)) limit $1";

pub(super) trait VectorSearch {
    async fn nearest(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<VectorHit>, StoreError>;

    async fn cosines(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<VectorHit>, StoreError>;

    async fn entities(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<EntityVectorHit>, StoreError>;

    async fn sync(
        &self,
        client: &Client,
        schema: &str,
        limit: usize,
        ids: &[&str],
    ) -> Result<usize, StoreError>;
}

pub(super) struct Scan;

pub(super) struct Pgvector {
    vs: String,
    hnsw: Mutex<HashSet<String>>,
}

pub(super) enum VectorBackend {
    Scan(Scan),
    Pgvector(Pgvector),
}

pub(super) static SCAN: VectorBackend = VectorBackend::Scan(Scan);

impl VectorBackend {
    pub(super) fn pgvector(vs: String) -> Self {
        Self::Pgvector(Pgvector {
            vs,
            hnsw: Mutex::new(HashSet::new()),
        })
    }
}

impl VectorSearch for VectorBackend {
    async fn nearest(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<VectorHit>, StoreError> {
        match self {
            Self::Scan(s) => s.nearest(client, model_id, query, ids, limit).await,
            Self::Pgvector(p) => p.nearest(client, model_id, query, ids, limit).await,
        }
    }

    async fn cosines(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<VectorHit>, StoreError> {
        match self {
            Self::Scan(s) => s.cosines(client, model_id, query, ids).await,
            Self::Pgvector(p) => p.cosines(client, model_id, query, ids).await,
        }
    }

    async fn entities(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<EntityVectorHit>, StoreError> {
        match self {
            Self::Scan(s) => s.entities(client, model_id, query, limit).await,
            Self::Pgvector(p) => p.entities(client, model_id, query, limit).await,
        }
    }

    async fn sync(
        &self,
        client: &Client,
        schema: &str,
        limit: usize,
        ids: &[&str],
    ) -> Result<usize, StoreError> {
        match self {
            Self::Scan(s) => s.sync(client, schema, limit, ids).await,
            Self::Pgvector(p) => p.sync(client, schema, limit, ids).await,
        }
    }
}

#[derive(Clone)]
pub(super) struct Packed {
    scale: f64,
    parts: Arc<[i16]>,
}

impl Packed {
    pub(super) fn new(unit: &[f32]) -> Self {
        let max = unit.iter().fold(f32::MIN_POSITIVE, |m, x| m.max(x.abs()));
        let one = f32::from(i16::MAX);
        Self {
            scale: f64::from(max) / f64::from(one),
            parts: unit
                .iter()
                .map(|x| (x / max * one).round() as i16)
                .collect(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.parts.len()
    }

    pub(super) fn dot(&self, query: &[f32]) -> f64 {
        let (xs, x_rest) = self.parts.as_chunks::<16>();
        let (ys, y_rest) = query.as_chunks::<16>();
        let mut lanes = [0.0_f32; 16];
        for (x, y) in xs.iter().zip(ys) {
            for ((sum, x), y) in lanes.iter_mut().zip(x).zip(y) {
                *sum += f32::from(*x) * y;
            }
        }
        let rest = x_rest.iter().zip(y_rest).map(|(x, y)| f32::from(*x) * y);
        lanes.into_iter().chain(rest).map(f64::from).sum::<f64>() * self.scale
    }
}

pub(super) fn row_unit(row: &Row, dims_at: usize, vec_at: usize) -> Option<Vec<f32>> {
    let dims = usize::try_from(row.get::<_, i32>(dims_at)).ok()?;
    decode_unit_f16_le(row.get(vec_at), dims)
}

pub(super) fn row_packed(row: &Row, dims_at: usize, vec_at: usize) -> Option<Packed> {
    row_unit(row, dims_at, vec_at).map(|unit| Packed::new(&unit))
}

fn by_cosine(a: f64, b: f64) -> std::cmp::Ordering {
    b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal)
}

pub(super) fn top(mut hits: Vec<VectorHit>, limit: usize) -> Vec<VectorHit> {
    hits.sort_by(|a, b| by_cosine(a.cosine, b.cosine).then_with(|| a.id.cmp(&b.id)));
    hits.truncate(limit);
    hits
}

pub(super) fn top_entities(mut hits: Vec<EntityVectorHit>, limit: usize) -> Vec<EntityVectorHit> {
    hits.sort_by(|a, b| by_cosine(a.cosine, b.cosine).then_with(|| a.node_id.cmp(&b.node_id)));
    hits.truncate(limit);
    hits
}

fn literal(model_id: &str) -> String {
    format!("'{}'", model_id.replace('\'', "''"))
}

fn halfvec_text(unit: &[f32]) -> String {
    let parts: Vec<String> = unit.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

fn hits_of(rows: &[Row]) -> Vec<VectorHit> {
    rows.iter()
        .map(|row| VectorHit {
            id: row.get(0),
            cosine: row.get(1),
        })
        .collect()
}

impl Scan {
    pub(super) async fn stream(
        client: &Client,
        sql: &str,
        params: &[&dyn Param],
        visit: impl FnMut(&Row),
    ) -> Result<(), StoreError> {
        client.each(sql, params, visit).await.map_err(store_error)
    }

    async fn each(
        client: &Client,
        model_id: &str,
        ids: &[String],
        mut visit: impl FnMut(String, Vec<f32>),
    ) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        Self::stream(client, &SCAN_IDS, &[&model_id, &ids], |row| {
            if let Some(unit) = row_unit(row, 1, 2) {
                visit(row.get(0), unit);
            }
        })
        .await
    }

    pub(super) async fn load(
        client: &Client,
        model_id: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
        let mut out: Vec<(String, Vec<f32>)> = Vec::new();
        Self::each(client, model_id, ids, |id, unit| out.push((id, unit))).await?;
        Ok(out)
    }
}

impl VectorSearch for Scan {
    async fn nearest(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<VectorHit>, StoreError> {
        let hits = self.cosines(client, model_id, query, ids).await?;
        Ok(top(hits, limit))
    }

    async fn cosines(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<VectorHit>, StoreError> {
        let mut hits: Vec<VectorHit> = Vec::new();
        Self::each(client, model_id, ids, |id, unit| {
            if unit.len() == query.len() {
                hits.push(VectorHit {
                    id,
                    cosine: Packed::new(&unit).dot(query),
                });
            }
        })
        .await?;
        Ok(hits)
    }

    async fn entities(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<EntityVectorHit>, StoreError> {
        let mut hits: Vec<EntityVectorHit> = Vec::new();
        Self::stream(client, &SCAN_ENTITIES, &[&model_id], |row| {
            let Some(unit) = row_unit(row, 1, 2).filter(|u| u.len() == query.len()) else {
                return;
            };
            hits.push(EntityVectorHit {
                node_id: row.get(0),
                cosine: Packed::new(&unit).dot(query),
                kind: row.get(3),
                label: row.get(4),
            });
        })
        .await?;
        Ok(top_entities(hits, limit))
    }

    async fn sync(
        &self,
        _client: &Client,
        _schema: &str,
        _limit: usize,
        _ids: &[&str],
    ) -> Result<usize, StoreError> {
        Ok(0)
    }
}

impl Pgvector {
    fn ty(&self, dims: usize) -> String {
        format!("{}.halfvec({dims})", schema::quote_schema(&self.vs))
    }

    fn distance(&self, dims: usize) -> String {
        format!(
            "(e.emb::{ty} operator({vs}.<=>) $1::text::{ty})",
            ty = self.ty(dims),
            vs = schema::quote_schema(&self.vs)
        )
    }

    async fn ensure_hnsw(
        &self,
        client: &Client,
        schema: &str,
        model_id: &str,
        dims: usize,
    ) -> Result<(), StoreError> {
        let digest = crate::core::content_hash::sha256_hex(&format!("{model_id}\u{0}{dims}"));
        let name = format!("memory_embeddings_hnsw_{}", &digest[..16]);
        let key = format!("{schema}.{name}");
        if self
            .hnsw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&key)
        {
            return Ok(());
        }
        let exists: bool = client
            .query_one(
                "select exists(
                    select 1
                    from pg_class c
                    join pg_namespace n on n.oid = c.relnamespace
                    join pg_index i on i.indexrelid = c.oid
                    where n.nspname = $1 and c.relname = $2 and i.indisvalid
                )",
                &[&schema, &name],
            )
            .await
            .map_err(store_error)?
            .get(0);
        if exists {
            self.hnsw
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key);
            return Ok(());
        }
        let sql = format!(
            "create index if not exists {name} on memory_embeddings using hnsw ((emb::{ty}) {vs}.halfvec_cosine_ops) where model_id = {m}",
            ty = self.ty(dims),
            vs = schema::quote_schema(&self.vs),
            m = literal(model_id)
        );
        client.batch_execute(&sql).await.map_err(store_error)?;
        self.hnsw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key);
        Ok(())
    }
}

impl VectorSearch for Pgvector {
    async fn nearest(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<VectorHit>, StoreError> {
        if ids.is_empty() || limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select e.node_id, 1 - {d} {cur} and e.emb is not null and e.model_id = {m} and e.node_id = any($2) order by {d} limit $3",
            d = self.distance(query.len()),
            cur = *CURRENT,
            m = literal(model_id)
        );
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = client
            .query(&sql, &[&halfvec_text(query), &ids, &lim])
            .await
            .map_err(store_error)?;
        Ok(top(hits_of(&rows), limit))
    }

    async fn cosines(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<VectorHit>, StoreError> {
        if ids.is_empty() || query.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select e.node_id, 1 - {d} {cur} and e.emb is not null and e.model_id = {m} and e.node_id = any($2)",
            d = self.distance(query.len()),
            cur = *CURRENT,
            m = literal(model_id)
        );
        let rows = client
            .query(&sql, &[&halfvec_text(query), &ids])
            .await
            .map_err(store_error)?;
        Ok(hits_of(&rows))
    }

    async fn entities(
        &self,
        client: &Client,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<EntityVectorHit>, StoreError> {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "select e.node_id, 1 - {d}, n.type, {LABEL} {cur} and e.emb is not null and e.model_id = {m} and n.content is null order by {d} limit $2",
            d = self.distance(query.len()),
            cur = *CURRENT,
            m = literal(model_id)
        );
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = client
            .query(&sql, &[&halfvec_text(query), &lim])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| EntityVectorHit {
                node_id: row.get(0),
                cosine: row.get(1),
                kind: row.get(2),
                label: row.get(3),
            })
            .collect())
    }

    async fn sync(
        &self,
        client: &Client,
        schema: &str,
        limit: usize,
        ids: &[&str],
    ) -> Result<usize, StoreError> {
        let lim = i64::try_from(limit.clamp(1, SYNC_BATCH_MAX)).unwrap_or(1);
        let rows = client
            .query(UNSYNCED, &[&lim, &ids])
            .await
            .map_err(store_error)?;
        let mut ids: Vec<String> = Vec::with_capacity(rows.len());
        let mut texts: Vec<String> = Vec::with_capacity(rows.len());
        let mut ats: Vec<i64> = Vec::with_capacity(rows.len());
        let mut models: Vec<(String, usize)> = Vec::new();
        for row in &rows {
            let Some(unit) = row_unit(row, 2, 3) else {
                continue;
            };
            let model: String = row.get(1);
            if !models.iter().any(|(m, d)| *m == model && *d == unit.len()) {
                models.push((model, unit.len()));
            }
            ids.push(row.get(0));
            texts.push(halfvec_text(&unit));
            ats.push(row.get(4));
        }
        if ids.is_empty() {
            return Ok(0);
        }
        let sql = format!(
            "update memory_embeddings e set emb = t.v::{}.halfvec, emb_at = e.updated_at \
from unnest($1::text[], $2::text[], $3::int8[]) as t(id, v, at) \
where e.node_id = t.id and (extract(epoch from e.updated_at) * 1000000)::bigint = t.at",
            schema::quote_schema(&self.vs)
        );
        let synced = client
            .execute(&sql, &[&ids, &texts, &ats])
            .await
            .map_err(store_error)?;
        for (model, dims) in models {
            self.ensure_hnsw(client, schema, &model, dims).await?;
        }
        Ok(usize::try_from(synced).unwrap_or(ids.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(seed: f64) -> Vec<f32> {
        let raw: Vec<f64> = (0..1539).map(|i| (seed * f64::from(i)).sin()).collect();
        let len = raw.iter().map(|x| x * x).sum::<f64>().sqrt();
        raw.iter().map(|x| (x / len) as f32).collect()
    }

    #[test]
    fn a_packed_vector_keeps_its_cosines() {
        let (a, b) = (unit(0.37), unit(0.3705));
        for (x, y) in [(&a, &a), (&a, &b), (&b, &b)] {
            let exact: f64 = x
                .iter()
                .zip(y)
                .map(|(x, y)| f64::from(*x) * f64::from(*y))
                .sum();
            assert!((Packed::new(x).dot(y) - exact).abs() < 5e-6);
        }
        assert_eq!(Packed::new(&[0.0; 4]).dot(&[1.0; 4]), 0.0);
    }
}
