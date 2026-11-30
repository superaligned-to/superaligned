//! Vectors in PostgreSQL, in the graph's own schema: pgvector `vector`
//! columns, ranked in SQL.
//!
//! A row is one node's vector in one space. It references `node_ids`, so it
//! cannot outlive its node.

use std::sync::Arc;

use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Row};

use crate::store::port::StoreError;
use crate::store::postgres::{Backend, PostgresStore, store_error};
use crate::store::vectors::{
    DISTANCE, ScoredRow, SpaceHeader, SpaceStatus, VectorError, VectorRow, check_rows,
};

const SELECT_EXT: &str = "select n.nspname from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'";
const BUMP: &str = "update schema_version set vector_revision = vector_revision + 1 where singleton returning vector_revision";
const SELECT_REVISION: &str = "select vector_revision from schema_version where singleton";
const SPACE_COLUMNS: &str = "space_id, model, dimensions, revision";
const FORGET_NODE: &str = "delete from vectors where node_id = $1";
const METADATA_MISSING: &str = "PostgreSQL vector metadata is missing";
pub const NO_PGVECTOR: &str = "the PostgreSQL database has no pgvector extension: install pgvector on the server (the pgvector/pgvector images ship it) and grant CREATE on the database";

pub(crate) async fn bump_revision(c: &Client) -> Result<i64, StoreError> {
    Ok(c.query_one(BUMP, &[]).await.map_err(store_error)?.get(0))
}

#[derive(Clone)]
pub struct PgVectors {
    backend: Arc<Backend>,
    ext: String,
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn space_of(r: &Row, at: usize) -> SpaceHeader {
    SpaceHeader {
        id: r.get(at),
        model: r.get(at + 1),
        dimensions: u32::try_from(r.get::<_, i32>(at + 2)).unwrap_or(0),
        revision: r.get(at + 3),
    }
}

async fn ext_schema(c: &Client) -> Result<Option<String>, StoreError> {
    let rows = c.query(SELECT_EXT, &[]).await.map_err(store_error)?;
    Ok(rows.first().map(|r| r.get(0)))
}

/// The vectors of the graph `store` is bound to.
pub async fn ensure_vector_schema(store: &PostgresStore) -> Result<PgVectors, StoreError> {
    let backend = store.backend();
    let ext = {
        let work = backend.work_client().await?;
        ext_schema(work.client()).await?
    };
    let ext = ext.ok_or_else(|| StoreError::message(NO_PGVECTOR))?;
    Ok(PgVectors {
        backend,
        ext: quote(&ext),
    })
}

impl Backend {
    /// Drops node `id`'s vectors ahead of the node itself, so the vector
    /// revision moves; the foreign key removes them either way.
    pub(crate) async fn forget_node_vectors(&self, id: &str) -> Result<(), StoreError> {
        let n = self
            .active_client()?
            .execute(FORGET_NODE, &[&id])
            .await
            .map_err(store_error)?;
        if n > 0 {
            self.mark_vectors();
        }
        Ok(())
    }
}

impl PgVectors {
    fn cast(&self) -> String {
        format!("::{}.vector", self.ext)
    }

    async fn query(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Result<Vec<Row>, StoreError> {
        self.backend
            .work_client()
            .await?
            .client()
            .query(sql, params)
            .await
            .map_err(store_error)
    }

    pub async fn space_status(&self, space_id: &str) -> Result<SpaceStatus, StoreError> {
        let rows = self
            .query(
                &format!(
                    "select {SPACE_COLUMNS} from vector_spaces s where exists \
                     (select 1 from vectors v where v.space_id = s.space_id) \
                     order by s.space_id"
                ),
                &[],
            )
            .await?;
        let spaces: Vec<SpaceHeader> = rows.iter().map(|r| space_of(r, 0)).collect();
        Ok(SpaceStatus {
            configured_present: spaces.iter().any(|s| s.id == space_id),
            other_spaces: spaces.into_iter().filter(|s| s.id != space_id).collect(),
        })
    }

    pub async fn space(&self, space_id: &str) -> Result<Option<SpaceHeader>, StoreError> {
        let rows = self
            .query(
                &format!("select {SPACE_COLUMNS} from vector_spaces where space_id = $1"),
                &[&space_id],
            )
            .await?;
        Ok(rows.first().map(|r| space_of(r, 0)))
    }

    pub async fn upsert(
        &self,
        space: &SpaceHeader,
        rows: Vec<VectorRow>,
    ) -> Result<(), VectorError> {
        check_rows(space, &rows)?;
        if rows.is_empty() {
            return Ok(());
        }
        let dims = i32::try_from(space.dimensions).unwrap_or(i32::MAX);
        let cast = self.cast();
        let b = Arc::clone(&self.backend);
        self.backend
            .transaction_result(|| async move {
                let c = b.active_client()?;
                c.execute(
                    "insert into vector_spaces(space_id, model, dimensions, revision, distance) \
                     values ($1, $2, $3, $4, $5) on conflict (space_id) do nothing",
                    &[&space.id, &space.model, &dims, &space.revision, &DISTANCE],
                )
                .await
                .map_err(store_error)?;
                let held = c
                    .query_one(
                        &format!("select {SPACE_COLUMNS} from vector_spaces where space_id = $1"),
                        &[&space.id],
                    )
                    .await
                    .map_err(store_error)?;
                let held = space_of(&held, 0);
                if held != *space {
                    return Ok(Err(VectorError::Space(format!(
                        "the space {} holds {} at {} dimensions and cannot take {} at {}; a space never changes, so name a new one",
                        space.id, held.model, held.dimensions, space.model, space.dimensions
                    ))));
                }
                let stmt = c
                    .prepare(&format!(
                        "insert into vectors(space_id, node_id, hash, embedding) values ($1, $2, $3, $4::real[]{cast}) \
                         on conflict (space_id, node_id) do update set hash = excluded.hash, embedding = excluded.embedding"
                    ))
                    .await
                    .map_err(store_error)?;
                for r in &rows {
                    let put = c
                        .execute(&stmt, &[&r.space_id, &r.memory_id, &r.hash, &r.v])
                        .await;
                    match put {
                        Ok(_) => {}
                        Err(e) if e.code() == Some(&SqlState::FOREIGN_KEY_VIOLATION) => {
                            b.request_rollback();
                            return Ok(Err(VectorError::NoNode(format!(
                                "vector for {} refused: no such node",
                                r.memory_id
                            ))));
                        }
                        Err(e) => return Err(store_error(e)),
                    }
                }
                b.mark_dirty(false);
                b.mark_vectors();
                Ok(Ok(()))
            })
            .await?
    }

    pub async fn lookup(
        &self,
        space_id: &str,
        ids: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        let rows = self
            .query(
                "select node_id, hash, embedding::real[] from vectors where space_id = $1 and node_id = any($2)",
                &[&space_id, &ids],
            )
            .await?;
        Ok(rows.iter().map(|r| row_of(space_id, r)).collect())
    }

    pub async fn search(
        &self,
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        let op = format!(
            "embedding operator({}.<=>) $1::real[]{}",
            self.ext,
            self.cast()
        );
        let q = query.to_vec();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .query(
                &format!(
                    "select node_id, 1 - ({op}) from vectors where space_id = $2 \
                     order by {op}, node_id limit $3"
                ),
                &[&q, &space_id, &limit],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| ScoredRow {
                memory_id: r.get(0),
                score: r.get(1),
            })
            .collect())
    }

    pub async fn forget(&self, id: &str) -> Result<(), StoreError> {
        let b = Arc::clone(&self.backend);
        let id = id.to_owned();
        self.backend
            .transaction_result(|| async move {
                let n = b
                    .active_client()?
                    .execute(FORGET_NODE, &[&id])
                    .await
                    .map_err(store_error)?;
                if n > 0 {
                    b.mark_dirty(false);
                    b.mark_vectors();
                }
                Ok(())
            })
            .await
    }

    pub async fn drop_space(&self, space_id: &str) -> Result<u64, StoreError> {
        let b = Arc::clone(&self.backend);
        let space_id = space_id.to_owned();
        self.backend
            .transaction_result(|| async move {
                let c = b.active_client()?;
                let n = c
                    .execute("delete from vectors where space_id = $1", &[&space_id])
                    .await
                    .map_err(store_error)?;
                if n > 0 {
                    bump_revision(&c).await?;
                    b.mark_dirty(false);
                }
                Ok(n)
            })
            .await
    }

    pub async fn count(&self, space_id: &str) -> Result<u64, StoreError> {
        let rows = self
            .query(
                "select count(*) from vectors where space_id = $1",
                &[&space_id],
            )
            .await?;
        Ok(rows
            .first()
            .map_or(0, |r| u64::try_from(r.get::<_, i64>(0)).unwrap_or(0)))
    }

    pub async fn iter(
        &self,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        let after = after.unwrap_or_default();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .query(
                "select node_id, hash, embedding::real[] from vectors where space_id = $1 \
                 and node_id collate \"C\" > $2 order by node_id collate \"C\" limit $3",
                &[&space_id, &after, &limit],
            )
            .await?;
        Ok(rows.iter().map(|r| row_of(space_id, r)).collect())
    }

    pub async fn layout(&self) -> Result<Vec<SpaceHeader>, StoreError> {
        let rows = self
            .query(
                "select distinct s.space_id, s.model, s.dimensions, s.revision \
                 from vectors v join vector_spaces s on s.space_id = v.space_id order by 1",
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| space_of(r, 0)).collect())
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        let rows = self.query(SELECT_REVISION, &[]).await?;
        let rev: i64 = rows
            .first()
            .map(|r| r.get(0))
            .ok_or_else(|| StoreError::message(METADATA_MISSING))?;
        Ok(format!("{}:v{rev}", self.backend.identity))
    }
}

fn row_of(space_id: &str, r: &Row) -> VectorRow {
    VectorRow {
        space_id: space_id.to_owned(),
        memory_id: r.get(0),
        hash: r.get(1),
        v: r.get(2),
    }
}
