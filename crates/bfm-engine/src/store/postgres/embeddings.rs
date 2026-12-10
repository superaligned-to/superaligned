use crate::store::port::{
    EmbeddingStoreStats, EmbeddingWatermark, MemoryEmbeddingRow, PendingEmbeddingRow,
};

use super::*;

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

const LOAD_EMBEDDINGS: &str = "select e.node_id, e.content_hash, e.model_id, e.dims, e.vec \
from memory_embeddings e \
join nodes n on n.id = e.node_id and n.revision_to is null and n.content is not null \
where e.model_id = $1 \
and lower(coalesce(n.properties->>'status', '')) not in ('archived', 'forgotten', 'retired') \
and not (nullif(trim(coalesce(n.properties->>'supersessionCause', '')), '') is not null and nullif(trim(coalesce(n.properties->>'supersededBy', '')), '') is null) \
and e.content_hash = coalesce(nullif(n.properties->>'contentHash', ''), encode(sha256(convert_to(n.content, 'UTF8')), 'hex')) \
order by e.node_id asc";

const LIST_PENDING: &str = "select n.id, \
coalesce(nullif(n.properties->>'contentHash', ''), encode(sha256(convert_to(n.content, 'UTF8')), 'hex')) as effective_hash, \
n.content \
from nodes n \
left join memory_embeddings e on e.node_id = n.id \
where n.revision_to is null \
and n.content is not null \
and length(trim(n.content)) > 0 \
and lower(coalesce(n.properties->>'status', '')) not in ('archived', 'forgotten', 'retired') \
and not (nullif(trim(coalesce(n.properties->>'supersessionCause', '')), '') is not null and nullif(trim(coalesce(n.properties->>'supersededBy', '')), '') is null) \
and ( \
  e.node_id is null \
  or e.model_id <> $1 \
  or e.content_hash <> coalesce(nullif(n.properties->>'contentHash', ''), encode(sha256(convert_to(n.content, 'UTF8')), 'hex')) \
) \
order by n.revision_from desc, n.id asc \
limit $2";

const EMBEDDING_STATS: &str = "select \
count(*)::bigint as total_live, \
count(*) filter ( \
  where e.node_id is not null \
  and e.model_id = $1 \
  and e.content_hash = coalesce(nullif(n.properties->>'contentHash', ''), encode(sha256(convert_to(n.content, 'UTF8')), 'hex')) \
)::bigint as embedded_for_model, \
count(*) filter (where e.node_id is not null and e.model_id <> $1)::bigint as stale_models \
from nodes n \
left join memory_embeddings e on e.node_id = n.id \
where n.revision_to is null and n.content is not null and length(trim(n.content)) > 0 \
and lower(coalesce(n.properties->>'status', '')) not in ('archived', 'forgotten', 'retired') \
and not (nullif(trim(coalesce(n.properties->>'supersessionCause', '')), '') is not null and nullif(trim(coalesce(n.properties->>'supersededBy', '')), '') is null)";

const EMBEDDING_WATERMARK: &str = "select \
count(*)::bigint, \
coalesce(to_char(max(e.updated_at) at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), ''), \
coalesce(sum(hashtext(e.node_id || ':' || e.content_hash))::bigint, 0) \
from memory_embeddings e \
join nodes n on n.id = e.node_id and n.revision_to is null and n.content is not null \
where e.model_id = $1 \
and lower(coalesce(n.properties->>'status', '')) not in ('archived', 'forgotten', 'retired') \
and not (nullif(trim(coalesce(n.properties->>'supersessionCause', '')), '') is not null and nullif(trim(coalesce(n.properties->>'supersededBy', '')), '') is null) \
and e.content_hash = coalesce(nullif(n.properties->>'contentHash', ''), encode(sha256(convert_to(n.content, 'UTF8')), 'hex'))";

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
        let work = self.work_client().await?;
        let written = work
            .client()
            .execute(
                UPSERT_EMBEDDINGS,
                &[&node_ids, &content_hashes, &model_ids, &dims, &vecs],
            )
            .await
            .map_err(store_error)?;
        Ok(usize::try_from(written).unwrap_or(rows.len()))
    }

    pub(super) async fn load_memory_embeddings(
        &self,
        model_id: &str,
    ) -> Result<Vec<MemoryEmbeddingRow>, StoreError> {
        let work = self.work_client().await?;
        let rows = work
            .client()
            .query(LOAD_EMBEDDINGS, &[&model_id])
            .await
            .map_err(store_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let dims_i32: i32 = row.get(3);
            let Ok(dims) = usize::try_from(dims_i32) else {
                continue;
            };
            out.push(MemoryEmbeddingRow {
                node_id: row.get(0),
                content_hash: row.get(1),
                model_id: row.get(2),
                dims,
                vec: row.get(4),
            });
        }
        Ok(out)
    }

    pub(super) async fn list_pending_embeddings(
        &self,
        model_id: &str,
        limit: usize,
    ) -> Result<Vec<PendingEmbeddingRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let work = self.work_client().await?;
        let rows = work
            .client()
            .query(LIST_PENDING, &[&model_id, &lim])
            .await
            .map_err(store_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(PendingEmbeddingRow {
                node_id: row.get(0),
                content_hash: row.get(1),
                content: row.get(2),
            });
        }
        Ok(out)
    }

    pub(super) async fn embedding_stats(
        &self,
        model_id: &str,
    ) -> Result<EmbeddingStoreStats, StoreError> {
        let work = self.work_client().await?;
        let row = work
            .client()
            .query_one(EMBEDDING_STATS, &[&model_id])
            .await
            .map_err(store_error)?;
        let total_live = u64::try_from(row.get::<_, i64>(0)).unwrap_or(0);
        let embedded_for_model = u64::try_from(row.get::<_, i64>(1)).unwrap_or(0);
        let stale_models = u64::try_from(row.get::<_, i64>(2)).unwrap_or(0);
        Ok(EmbeddingStoreStats {
            total_live,
            embedded_for_model,
            pending_for_model: total_live.saturating_sub(embedded_for_model),
            stale_models,
        })
    }

    pub(super) async fn embedding_watermark(
        &self,
        model_id: &str,
    ) -> Result<EmbeddingWatermark, StoreError> {
        let work = self.work_client().await?;
        let row = work
            .client()
            .query_one(EMBEDDING_WATERMARK, &[&model_id])
            .await
            .map_err(store_error)?;
        Ok(EmbeddingWatermark {
            count: u64::try_from(row.get::<_, i64>(0)).unwrap_or(0),
            max_updated_at: row.get(1),
            digest: row.get(2),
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

    pub async fn load_memory_embeddings(
        &self,
        model_id: &str,
    ) -> Result<Vec<MemoryEmbeddingRow>, StoreError> {
        self.backend.load_memory_embeddings(model_id).await
    }

    pub async fn list_pending_embeddings(
        &self,
        model_id: &str,
        limit: usize,
    ) -> Result<Vec<PendingEmbeddingRow>, StoreError> {
        self.backend.list_pending_embeddings(model_id, limit).await
    }

    pub async fn embedding_stats(&self, model_id: &str) -> Result<EmbeddingStoreStats, StoreError> {
        self.backend.embedding_stats(model_id).await
    }

    pub async fn embedding_watermark(
        &self,
        model_id: &str,
    ) -> Result<EmbeddingWatermark, StoreError> {
        self.backend.embedding_watermark(model_id).await
    }

    pub async fn clear_memory_embeddings(&self) -> Result<u64, StoreError> {
        self.backend.clear_memory_embeddings().await
    }
}
