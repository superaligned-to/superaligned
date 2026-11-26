//! Vectors in PostgreSQL, in the graph's own schema and on its ladder: the
//! tables arrive with schema version 7. `native` keeps embeddings as pgvector
//! `vector` and ranks in SQL; `portable` keeps `real[]` when the extension
//! cannot be created and ranks exactly in Rust over rows cached per
//! (owner kind, space).
//!
//! A row is one owner's vector in one space. A node vector references
//! `node_ids`, so it cannot outlive its node; a turn vector names its turn.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bfm_core::namespaces::NAMESPACE;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Row};

use crate::port::StoreError;
use crate::postgres::{Backend, PostgresStore, detached, store_error};
use crate::schema::ADVISORY_XACT_LOCK;
use crate::vectors::{
    DISTANCE, Entry, Owner, ScoredRow, SpaceHeader, SpaceStatus, VectorError, VectorOp, VectorRow,
    check_rows, normalized, overlay, top_unit, touches,
};

const ADD_META: &str = "alter table schema_version add column vector_mode text, add column vector_revision bigint not null default 0";
const SET_MODE: &str = "update schema_version set vector_mode = $1 where singleton";
const SELECT_MODE: &str = "select vector_mode from schema_version where singleton";
const SELECT_OLD: &str = "select to_regclass('vector_schema_version') is not null";
const SELECT_EXT: &str = "select n.nspname from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'";
const BUMP: &str = "update schema_version set vector_revision = vector_revision + 1 where singleton returning vector_revision";
const SELECT_REVISION: &str = "select vector_revision from schema_version where singleton";
const CREATE_SPACES: &str = "create table vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text, distance text not null)";
const INDEXES: &str = "create unique index vectors_node on vectors(space_id, node_id) where node_id is not null; \
create unique index vectors_turn on vectors(space_id, turn_id) where turn_id is not null; \
create index vectors_node_id on vectors(node_id)";
const SPACE_COLUMNS: &str = "space_id, model, dimensions, revision";
const FORGET_NODE: &str = "delete from vectors where node_id = $1";
const METADATA_MISSING: &str = "PostgreSQL vector metadata is missing";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorMode {
    Native,
    Portable,
}

impl VectorMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            VectorMode::Native => "native",
            VectorMode::Portable => "portable",
        }
    }

    fn parse(stored: &str) -> Result<Self, StoreError> {
        match stored {
            "native" => Ok(VectorMode::Native),
            "portable" => Ok(VectorMode::Portable),
            other => Err(StoreError::message(format!(
                "unknown PostgreSQL vector mode {other}"
            ))),
        }
    }
}

type Loaded = Arc<Vec<Entry>>;
type Spaces = HashMap<(Owner, String), Loaded>;
type Cache = (Option<i64>, Spaces);

pub(crate) async fn bump_revision(c: &Client) -> Result<i64, StoreError> {
    Ok(c.query_one(BUMP, &[]).await.map_err(store_error)?.get(0))
}

fn advance(cache: &Mutex<Cache>, new: i64, ops: &[VectorOp]) {
    let mut c = cache.lock().unwrap_or_else(|p| p.into_inner());
    if c.0 != Some(new - 1) {
        return;
    }
    for ((owner, space_id), list) in &mut c.1 {
        if touches(ops, *owner, space_id) {
            *list = Arc::new(overlay(list, ops, *owner, space_id));
        }
    }
    c.0 = Some(new);
}

#[derive(Clone)]
pub struct PgVectors {
    backend: Arc<Backend>,
    mode: VectorMode,
    ext: String,
    cache: Arc<Mutex<Cache>>,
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

async fn create(c: &Client) -> Result<VectorMode, StoreError> {
    let mut ext = ext_schema(c).await?;
    if ext.is_none() {
        // Extensions are per database, so two schemas creating it at once
        // would race; the loser would fall back to portable for good.
        c.query(ADVISORY_XACT_LOCK, &[&"memory:vectors:extension"])
            .await
            .map_err(store_error)?;
        ext = ext_schema(c).await?;
    }
    if ext.is_none() {
        // A managed database may refuse CREATE EXTENSION; the savepoint
        // keeps that refusal from aborting the migration.
        c.batch_execute("savepoint memory_vector")
            .await
            .map_err(store_error)?;
        let made = c
            .batch_execute("create extension if not exists vector schema public")
            .await;
        let undo = if made.is_ok() {
            "release savepoint memory_vector"
        } else {
            "rollback to savepoint memory_vector"
        };
        c.batch_execute(undo).await.map_err(store_error)?;
        ext = ext_schema(c).await?;
    }
    let (mode, ty) = match &ext {
        Some(s) => (VectorMode::Native, format!("{}.vector", quote(s))),
        None => (VectorMode::Portable, "real[]".to_owned()),
    };
    c.batch_execute(&format!(
        "{CREATE_SPACES}; \
         create table vectors (space_id text not null references vector_spaces, hash text, embedding {ty} not null, \
         node_id text references node_ids(id) on delete cascade, turn_id text, check ((node_id is null) <> (turn_id is null))); \
         {INDEXES}"
    ))
    .await
    .map_err(store_error)?;
    Ok(mode)
}

async fn rekey(c: &Client) -> Result<VectorMode, StoreError> {
    let stored: String = c
        .query_one("select mode from vector_schema_version", &[])
        .await
        .map_err(store_error)?
        .get(0);
    let mode = VectorMode::parse(&stored)?;
    c.batch_execute(&format!(
        "alter table vector_spaces add column distance text not null default '{DISTANCE}'; \
         alter table vector_spaces alter column distance drop default; \
         alter table vectors add column node_id text references node_ids(id) on delete cascade, add column turn_id text; \
         delete from vectors v where v.namespace <> 'sources:{NAMESPACE}' \
         and not (v.namespace = '{NAMESPACE}' and exists (select 1 from node_ids n where n.id = v.memory_id)); \
         delete from vectors v using vectors w where w.namespace = v.namespace and w.space_id = v.space_id \
         and w.memory_id = v.memory_id and w.ctid > v.ctid; \
         update vectors set node_id = case when namespace = '{NAMESPACE}' then memory_id end, \
         turn_id = case when namespace <> '{NAMESPACE}' then memory_id end; \
         alter table vectors drop column namespace, drop column memory_id, alter column hash drop not null, \
         add check ((node_id is null) <> (turn_id is null)); \
         {INDEXES}; \
         drop table vector_schema_version"
    ))
    .await
    .map_err(store_error)?;
    Ok(mode)
}

/// The vector step of schema version 7, run inside the migration transaction
/// once the graph tables exist. A store that never held vectors gets the
/// tables, in `native` mode when pgvector is (or can be) installed and in
/// `portable` otherwise. A store that held them under their own ladder keeps
/// its mode and every embedding: a row of the one pool becomes its node's
/// vector, a row of the turn pool its turn's, and a row whose node is gone
/// or that no reader owns is dropped. Where a node held several rows in one
/// space, from content it no longer has, one stays.
pub(crate) async fn install(c: &Client) -> Result<(), StoreError> {
    c.batch_execute(ADD_META).await.map_err(store_error)?;
    let old: bool = c
        .query_one(SELECT_OLD, &[])
        .await
        .map_err(store_error)?
        .get(0);
    let mode = if old { rekey(c).await? } else { create(c).await? };
    c.execute(SET_MODE, &[&mode.as_str()])
        .await
        .map_err(store_error)?;
    Ok(())
}

/// The vectors of the graph `store` is bound to, in the mode its schema was
/// created with.
pub async fn ensure_vector_schema(store: &PostgresStore) -> Result<PgVectors, StoreError> {
    let backend = store.backend();
    let (stored, ext) = {
        let work = backend.work_client().await?;
        let c = work.client();
        let stored: Option<String> = c
            .query_one(SELECT_MODE, &[])
            .await
            .map_err(store_error)?
            .get(0);
        (stored, ext_schema(c).await?)
    };
    let mode = VectorMode::parse(
        stored
            .as_deref()
            .ok_or_else(|| StoreError::message(METADATA_MISSING))?,
    )?;
    if mode == VectorMode::Native && ext.is_none() {
        return Err(StoreError::message(
            "the vectors table is pgvector-typed but the vector extension is not installed",
        ));
    }
    Ok(PgVectors {
        backend,
        mode,
        ext: ext.map(|s| quote(&s)).unwrap_or_default(),
        cache: Arc::new(Mutex::new((None, HashMap::new()))),
    })
}

impl Backend {
    /// Drops node `id`'s vectors ahead of the node itself, so a cached space
    /// learns of it; the foreign key removes them either way.
    pub(crate) async fn forget_node_vectors(&self, id: &str) -> Result<(), StoreError> {
        let n = self
            .active_client()?
            .execute(FORGET_NODE, &[&id])
            .await
            .map_err(store_error)?;
        if n > 0 {
            self.push_vector_op(VectorOp::Forget {
                owner: Owner::Node,
                id: id.to_owned(),
            });
        }
        Ok(())
    }
}

impl PgVectors {
    #[must_use]
    pub fn mode(&self) -> VectorMode {
        self.mode
    }

    fn cast(&self) -> String {
        match self.mode {
            VectorMode::Native => format!("::{}.vector", self.ext),
            VectorMode::Portable => String::new(),
        }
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

    pub async fn space_status(
        &self,
        owner: Owner,
        space_id: &str,
    ) -> Result<SpaceStatus, StoreError> {
        let col = owner.column();
        let rows = self
            .query(
                &format!(
                    "select {SPACE_COLUMNS} from vector_spaces s where exists \
                     (select 1 from vectors v where v.space_id = s.space_id and v.{col} is not null) \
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
        let cache = Arc::clone(&self.cache);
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
                for owner in [Owner::Node, Owner::Turn] {
                    let col = owner.column();
                    let part: Vec<&VectorRow> = rows.iter().filter(|r| r.owner == owner).collect();
                    if part.is_empty() {
                        continue;
                    }
                    let stmt = c
                        .prepare(&format!(
                            "insert into vectors(space_id, {col}, hash, embedding) values ($1, $2, $3, $4::real[]{cast}) \
                             on conflict (space_id, {col}) where {col} is not null \
                             do update set hash = excluded.hash, embedding = excluded.embedding"
                        ))
                        .await
                        .map_err(store_error)?;
                    for r in part {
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
                }
                b.mark_dirty(false);
                b.push_vector_op(VectorOp::Upsert(rows));
                b.on_vector_commit(move |new, ops| advance(&cache, new, &ops));
                Ok(Ok(()))
            })
            .await?
    }

    pub async fn lookup(
        &self,
        owner: Owner,
        space_id: &str,
        ids: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        let col = owner.column();
        let rows = self
            .query(
                &format!(
                    "select {col}, hash, embedding::real[] from vectors where space_id = $1 and {col} = any($2)"
                ),
                &[&space_id, &ids],
            )
            .await?;
        Ok(rows.iter().map(|r| row_of(owner, space_id, r)).collect())
    }

    async fn loaded(&self, owner: Owner, space_id: &str) -> Result<Loaded, StoreError> {
        let ops = self.backend.vector_ops();
        let base = detached(self.committed(owner, space_id)).await?;
        if touches(&ops, owner, space_id) {
            return Ok(Arc::new(overlay(&base, &ops, owner, space_id)));
        }
        Ok(base)
    }

    async fn committed(&self, owner: Owner, space_id: &str) -> Result<Loaded, StoreError> {
        let rev: i64 = self
            .query(SELECT_REVISION, &[])
            .await?
            .first()
            .map(|r| r.get(0))
            .ok_or_else(|| StoreError::message(METADATA_MISSING))?;
        let key = (owner, space_id.to_owned());
        let seen = {
            let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if cache.0.is_none_or(|r| r < rev) {
                *cache = (Some(rev), HashMap::new());
            }
            if let Some(hit) = cache.1.get(&key) {
                return Ok(Arc::clone(hit));
            }
            cache.0
        };
        let col = owner.column();
        let rows = self
            .query(
                &format!(
                    "select {col}, embedding::real[] from vectors where space_id = $1 and {col} is not null"
                ),
                &[&space_id],
            )
            .await?;
        let rows: Loaded = Arc::new(
            rows.iter()
                .map(|r| Arc::new((r.get(0), normalized(&r.get::<_, Vec<f32>>(1)))))
                .collect(),
        );
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.0 == seen {
            cache.1.insert(key, Arc::clone(&rows));
        }
        Ok(rows)
    }

    pub async fn search(
        &self,
        owner: Owner,
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        if self.mode == VectorMode::Portable {
            return Ok(top_unit(
                query,
                &self.loaded(owner, space_id).await?,
                limit,
            ));
        }
        let col = owner.column();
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
                    "select {col}, 1 - ({op}) from vectors where space_id = $2 and {col} is not null \
                     order by {op}, {col} limit $3"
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

    pub async fn forget(&self, owner: Owner, id: &str) -> Result<(), StoreError> {
        let b = Arc::clone(&self.backend);
        let cache = Arc::clone(&self.cache);
        let sql = format!("delete from vectors where {} = $1", owner.column());
        let id = id.to_owned();
        self.backend
            .transaction_result(|| async move {
                let n = b
                    .active_client()?
                    .execute(&sql, &[&id])
                    .await
                    .map_err(store_error)?;
                if n > 0 {
                    b.mark_dirty(false);
                    b.push_vector_op(VectorOp::Forget { owner, id });
                    b.on_vector_commit(move |new, ops| advance(&cache, new, &ops));
                }
                Ok(())
            })
            .await
    }

    pub async fn drop_space(&self, owner: Owner, space_id: &str) -> Result<u64, StoreError> {
        let b = Arc::clone(&self.backend);
        let sql = format!(
            "delete from vectors where space_id = $1 and {} is not null",
            owner.column()
        );
        let space_id = space_id.to_owned();
        self.backend
            .transaction_result(|| async move {
                let c = b.active_client()?;
                let n = c.execute(&sql, &[&space_id]).await.map_err(store_error)?;
                if n > 0 {
                    bump_revision(&c).await?;
                    b.mark_dirty(false);
                }
                Ok(n)
            })
            .await
    }

    pub async fn count(&self, owner: Owner, space_id: &str) -> Result<u64, StoreError> {
        let rows = self
            .query(
                &format!(
                    "select count(*) from vectors where space_id = $1 and {} is not null",
                    owner.column()
                ),
                &[&space_id],
            )
            .await?;
        Ok(rows
            .first()
            .map_or(0, |r| u64::try_from(r.get::<_, i64>(0)).unwrap_or(0)))
    }

    pub async fn iter(
        &self,
        owner: Owner,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        let col = owner.column();
        let after = after.unwrap_or_default();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .query(
                &format!(
                    "select {col}, hash, embedding::real[] from vectors where space_id = $1 \
                     and {col} collate \"C\" > $2 order by {col} collate \"C\" limit $3"
                ),
                &[&space_id, &after, &limit],
            )
            .await?;
        Ok(rows.iter().map(|r| row_of(owner, space_id, r)).collect())
    }

    pub async fn layout(&self) -> Result<Vec<(Owner, SpaceHeader)>, StoreError> {
        let rows = self
            .query(
                "select distinct v.turn_id is not null, s.space_id, s.model, s.dimensions, s.revision \
                 from vectors v join vector_spaces s on s.space_id = v.space_id order by 1, 2",
                &[],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let owner = if r.get(0) { Owner::Turn } else { Owner::Node };
                (owner, space_of(r, 1))
            })
            .collect())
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

fn row_of(owner: Owner, space_id: &str, r: &Row) -> VectorRow {
    VectorRow {
        owner,
        space_id: space_id.to_owned(),
        memory_id: r.get(0),
        hash: r.get(1),
        v: r.get(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(owner: Owner, id: &str, x: f32) -> VectorRow {
        VectorRow {
            owner,
            space_id: "s".to_owned(),
            hash: None,
            memory_id: id.to_owned(),
            v: vec![x],
        }
    }

    fn ids(list: &[Entry]) -> Vec<(String, f32)> {
        list.iter().map(|e| (e.0.clone(), e.1[0])).collect()
    }

    #[test]
    fn overlay_replaces_by_owner_appends_new_and_forgets_within_one_owner_kind() {
        let base: Vec<Entry> = vec![
            Arc::new(("m1".to_owned(), vec![1.0])),
            Arc::new(("m2".to_owned(), vec![1.0])),
        ];
        let ops = [
            VectorOp::Upsert(vec![
                row(Owner::Node, "m1", -9.0),
                row(Owner::Node, "m3", 3.0),
                row(Owner::Turn, "m4", 4.0),
            ]),
            VectorOp::Forget {
                owner: Owner::Node,
                id: "m2".to_owned(),
            },
            VectorOp::Forget {
                owner: Owner::Turn,
                id: "m3".to_owned(),
            },
        ];
        assert!(touches(&ops, Owner::Node, "s") && touches(&ops, Owner::Turn, "s"));
        assert!(!touches(&ops[..1], Owner::Node, "other"));
        assert_eq!(
            ids(&overlay(&base, &ops, Owner::Node, "s")),
            vec![("m1".to_owned(), -1.0), ("m3".to_owned(), 1.0)]
        );
    }

    #[test]
    fn advance_moves_only_a_cache_one_revision_behind() {
        let base: Loaded = Arc::new(vec![Arc::new(("m1".to_owned(), vec![1.0]))]);
        let key = (Owner::Node, "s".to_owned());
        let cache = Mutex::new((Some(4), HashMap::from([(key.clone(), Arc::clone(&base))])));
        let ops = [VectorOp::Upsert(vec![row(Owner::Node, "m2", 2.0)])];
        advance(&cache, 7, &ops);
        assert_eq!(cache.lock().unwrap_or_else(|p| p.into_inner()).0, Some(4));
        advance(&cache, 5, &ops);
        let c = cache.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(c.0, Some(5));
        assert_eq!(c.1.get(&key).map(|l| l.len()), Some(2));
    }
}
