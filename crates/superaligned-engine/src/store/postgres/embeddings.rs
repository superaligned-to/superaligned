use std::sync::LazyLock;

use crate::core::search::vector::VectorHit;
use crate::store::port::{
    EmbeddingStoreStats, EntityVectorHit, MemoryEmbeddingRow, PendingEmbeddingRow,
};
use crate::store::postgres::vectors::{Scan, VectorSearch};

use super::*;

const LIVE: &str = "n.revision_to is null \
and lower(coalesce(n.properties->>'status', '')) not in ('archived', 'forgotten', 'retired') \
and not (nullif(trim(coalesce(n.properties->>'supersessionCause', '')), '') is not null and nullif(trim(coalesce(n.properties->>'supersededBy', '')), '') is null)";

pub(super) const LABEL: &str = "coalesce(nullif(trim(n.properties->>'name'), ''), nullif(trim(n.properties->>'title'), ''), nullif(trim(n.properties->>'key'), ''))";

static EMBEDDABLE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "((n.content is not null and length(trim(n.content)) > 0) or (n.content is null \
and n.type not in ('node_type', 'edge_type', 'property_def') \
and not (n.properties ? 'session') and {LABEL} is not null))"
    )
});

static TEXT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "case when n.content is not null then n.content else n.type || ': ' || {LABEL} || coalesce(E'\\n' || \
(select string_agg(j.key || ': ' || j.value, E'\\n' order by j.key) from jsonb_each_text(n.properties) j \
where j.key not in ('name', 'status', 'contentHash', 'session', 'supersededBy', 'supersessionCause') \
and jsonb_typeof(n.properties -> j.key) in ('string', 'number', 'boolean')), '') end"
    )
});

static HASH: LazyLock<String> = LazyLock::new(|| {
    format!(
        "case when n.content is not null then coalesce(nullif(n.properties->>'contentHash', ''), \
encode(sha256(convert_to(n.content, 'UTF8')), 'hex')) else encode(sha256(convert_to({}, 'UTF8')), 'hex') end",
        *TEXT
    )
});

static MATCH: LazyLock<String> = LazyLock::new(|| {
    format!(
        "nodes n on n.id = e.node_id and {LIVE} and {} and e.content_hash = {}",
        *EMBEDDABLE, *HASH
    )
});

pub(super) static CURRENT: LazyLock<String> =
    LazyLock::new(|| format!("from memory_embeddings e join {} where true", *MATCH));

pub(super) static CHECKED: LazyLock<String> =
    LazyLock::new(|| format!("memory_embeddings e left join {}", *MATCH));

static LIST_PENDING: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select n.id, {hash}, {text} from nodes n left join memory_embeddings e on e.node_id = n.id \
where {LIVE} and {emb} and ($2::bigint is null or n.revision_from > $2) \
and (e.node_id is null or e.model_id <> $1 or e.content_hash <> {hash}) \
order by n.revision_from desc, n.id asc limit $3",
        hash = *HASH,
        text = *TEXT,
        emb = *EMBEDDABLE
    )
});

static EMBEDDING_STATS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select count(*)::bigint, \
count(*) filter (where e.node_id is not null and e.model_id = $1 and e.content_hash = {hash})::bigint, \
count(*) filter (where e.node_id is not null and e.model_id <> $1)::bigint, \
coalesce(max(e.dims) filter (where e.model_id = $1), 0) \
from nodes n left join memory_embeddings e on e.node_id = n.id where {LIVE} and {emb}",
        hash = *HASH,
        emb = *EMBEDDABLE
    )
});

static HAS_CURRENT: LazyLock<String> =
    LazyLock::new(|| format!("select exists(select 1 {} and e.model_id = $1)", *CURRENT));

pub(super) static SCAN_IDS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select e.node_id, e.dims, e.vec {} and e.model_id = $1 and e.node_id = any($2)",
        *CURRENT
    )
});

pub(super) static SCAN_ENTITIES: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select e.node_id, e.dims, e.vec, n.type, {LABEL} {} and e.model_id = $1 and n.content is null",
        *CURRENT
    )
});

const UPSERT_EMBEDDINGS: &str = "insert into memory_embeddings (node_id, content_hash, model_id, dims, vec, updated_at) \
select t.node_id, t.content_hash, t.model_id, t.dims, t.vec, clock_timestamp() \
from unnest($1::text[], $2::text[], $3::text[], $4::int4[], $5::bytea[]) \
as t(node_id, content_hash, model_id, dims, vec) \
join node_ids n on n.id = t.node_id \
on conflict (node_id) do update set \
content_hash = excluded.content_hash, \
model_id = excluded.model_id, \
dims = excluded.dims, \
vec = excluded.vec, \
updated_at = clock_timestamp()";

const CLEAR_EMBEDDINGS: &str = "delete from memory_embeddings";

impl Backend {
    pub(super) async fn upsert_memory_embeddings(
        &self,
        rows: &[MemoryEmbeddingRow],
    ) -> Result<usize, StoreError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut node_ids: Vec<&str> = Vec::with_capacity(rows.len());
        let mut content_hashes: Vec<&str> = Vec::with_capacity(rows.len());
        let mut model_ids: Vec<&str> = Vec::with_capacity(rows.len());
        let mut dims: Vec<i32> = Vec::with_capacity(rows.len());
        let mut vecs: Vec<&[u8]> = Vec::with_capacity(rows.len());
        for row in rows {
            let dim_i32 = i32::try_from(row.dims)
                .map_err(|_| StoreError::message("embedding dimensions exceed i32"))?;
            node_ids.push(row.node_id.as_str());
            content_hashes.push(row.content_hash.as_str());
            model_ids.push(row.model_id.as_str());
            dims.push(dim_i32);
            vecs.push(row.vec.as_slice());
        }
        let copy = if self.scans_vectors() {
            ""
        } else {
            ", emb = null"
        };
        let work = self.work_client().await?;
        let written = work
            .client()
            .execute(
                &format!("{UPSERT_EMBEDDINGS}{copy}"),
                &[&node_ids, &content_hashes, &model_ids, &dims, &vecs],
            )
            .await
            .map_err(store_error)?;
        self.vectors()
            .sync(work.client(), &self.schema, rows.len(), &node_ids)
            .await?;
        Ok(usize::try_from(written).unwrap_or(rows.len()))
    }

    pub(super) async fn sync_vector_column(&self, limit: usize) -> Result<usize, StoreError> {
        let work = self.work_client().await?;
        self.vectors()
            .sync(work.client(), &self.schema, limit, &[])
            .await
    }

    pub(super) async fn has_embeddings(&self, model_id: &str) -> Result<bool, StoreError> {
        if self.in_transaction() {
            return self.has_current(model_id).await;
        }
        if self.scans_vectors()
            && let Some(set) = self.held_vectors(model_id).await?
        {
            return Ok(set.has_vectors());
        }
        let stamp = self.embedding_stamp().await?;
        let mut last = self.embedded.lock().await;
        if let Some((at, model, found)) = last.as_ref()
            && *at == stamp
            && model == model_id
        {
            return Ok(*found);
        }
        let found = self.has_current(model_id).await?;
        *last = Some((stamp, model_id.to_owned(), found));
        Ok(found)
    }

    async fn has_current(&self, model_id: &str) -> Result<bool, StoreError> {
        let work = self.work_client().await?;
        let row = work
            .client()
            .query_one(&HAS_CURRENT, &[&model_id])
            .await
            .map_err(store_error)?;
        Ok(row.get(0))
    }

    pub(super) async fn nearest_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<VectorHit>, StoreError> {
        if ids.is_empty() || limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        if self.scans_vectors()
            && let Some(set) = self.held_vectors(model_id).await?
        {
            return Ok(set.nearest(query, ids, limit));
        }
        let work = self.work_client().await?;
        self.vectors()
            .nearest(work.client(), model_id, query, ids, limit)
            .await
    }

    pub(super) async fn embedding_cosines(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<VectorHit>, StoreError> {
        if ids.is_empty() || query.is_empty() {
            return Ok(Vec::new());
        }
        if self.scans_vectors()
            && let Some(set) = self.held_vectors(model_id).await?
        {
            return Ok(set.cosines(query, ids));
        }
        let work = self.work_client().await?;
        self.vectors()
            .cosines(work.client(), model_id, query, ids)
            .await
    }

    pub(super) async fn nearest_entity_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<EntityVectorHit>, StoreError> {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        if self.scans_vectors()
            && let Some(set) = self.held_vectors(model_id).await?
        {
            return Ok(set.entities(query, limit));
        }
        let work = self.work_client().await?;
        self.vectors()
            .entities(work.client(), model_id, query, limit)
            .await
    }

    pub(super) async fn load_embeddings(
        &self,
        model_id: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
        let work = self.work_client().await?;
        Scan::load(work.client(), model_id, ids).await
    }

    pub(super) async fn list_pending_embeddings(
        &self,
        model_id: &str,
        changed_after: Option<i64>,
        limit: usize,
    ) -> Result<Vec<PendingEmbeddingRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let work = self.work_client().await?;
        let rows = work
            .client()
            .query(&LIST_PENDING, &[&model_id, &changed_after, &lim])
            .await
            .map_err(store_error)?;
        Ok(rows
            .into_iter()
            .map(|row| PendingEmbeddingRow {
                node_id: row.get(0),
                content_hash: row.get(1),
                content: row.get(2),
            })
            .collect())
    }

    pub(super) async fn embedding_stats(
        &self,
        model_id: &str,
    ) -> Result<EmbeddingStoreStats, StoreError> {
        let work = self.work_client().await?;
        let row = work
            .client()
            .query_one(&EMBEDDING_STATS, &[&model_id])
            .await
            .map_err(store_error)?;
        let total_live = u64::try_from(row.get::<_, i64>(0)).unwrap_or(0);
        let embedded_for_model = u64::try_from(row.get::<_, i64>(1)).unwrap_or(0);
        let stale_models = u64::try_from(row.get::<_, i64>(2)).unwrap_or(0);
        let dims = usize::try_from(row.get::<_, i32>(3)).unwrap_or(0);
        Ok(EmbeddingStoreStats {
            total_live,
            embedded_for_model,
            pending_for_model: total_live.saturating_sub(embedded_for_model),
            stale_models,
            dims,
        })
    }

    pub(super) async fn clear_memory_embeddings(&self) -> Result<u64, StoreError> {
        let work = self.work_client().await?;
        work.client()
            .execute(CLEAR_EMBEDDINGS, &[])
            .await
            .map_err(store_error)
    }
}

impl PostgresStorage {
    pub async fn upsert_memory_embeddings(
        &self,
        rows: &[MemoryEmbeddingRow],
    ) -> Result<usize, StoreError> {
        self.backend.upsert_memory_embeddings(rows).await
    }

    pub async fn list_pending_embeddings(
        &self,
        model_id: &str,
        changed_after: Option<i64>,
        limit: usize,
    ) -> Result<Vec<PendingEmbeddingRow>, StoreError> {
        self.backend
            .list_pending_embeddings(model_id, changed_after, limit)
            .await
    }

    pub async fn embedding_stats(&self, model_id: &str) -> Result<EmbeddingStoreStats, StoreError> {
        self.backend.embedding_stats(model_id).await
    }

    pub async fn clear_memory_embeddings(&self) -> Result<u64, StoreError> {
        self.backend.clear_memory_embeddings().await
    }
}
