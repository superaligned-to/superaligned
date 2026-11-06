//! Vectors in PostgreSQL, beside the v3 tables but outside its ladder: the
//! stored `schema_version` stays 3, so the Node engine still opens the
//! database. `native` keeps embeddings as pgvector `vector` and ranks in SQL;
//! `portable` keeps `real[]` when the extension cannot be created and ranks
//! exactly in Rust over rows cached per (namespace, space).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio_postgres::{Client, Row};

use crate::port::StoreError;
use crate::postgres::{Backend, PostgresStore, detached, store_error};
use crate::schema::ADVISORY_XACT_LOCK;
use crate::vectors::{ScoredRow, SpaceHeader, SpaceStatus, VectorRow, cosine, rank};

pub const VECTOR_SCHEMA_VERSION: i32 = 1;

const CREATE_META: &str = "create table if not exists vector_schema_version (singleton boolean primary key default true check (singleton), version integer not null, mode text not null, revision bigint not null default 0)";
const CREATE_SPACES: &str = "create table if not exists vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text)";
const SELECT_EXT: &str = "select n.nspname from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'";
const BUMP: &str =
    "update vector_schema_version set revision = revision + 1 where singleton returning revision";
const COLUMNS: &str = "select namespace, space_id, hash, memory_id, embedding::real[] from vectors";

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
}

type Entry = Arc<(String, String, Vec<f32>)>;
type Loaded = Arc<Vec<Entry>>;
type Spaces = HashMap<(String, String), Loaded>;
type Cache = (Option<i64>, Spaces);

#[derive(Clone, Debug)]
pub(crate) enum VectorOp {
    Upsert(Vec<VectorRow>),
    Forget {
        namespace: String,
        memory_id: String,
    },
}

fn touches(ops: &[VectorOp], ns: &str, space_id: &str) -> bool {
    ops.iter().any(|op| match op {
        VectorOp::Upsert(rows) => rows
            .iter()
            .any(|r| r.namespace == ns && r.space_id == space_id),
        VectorOp::Forget { namespace, .. } => namespace == ns,
    })
}

fn overlay(base: &[Entry], ops: &[VectorOp], ns: &str, space_id: &str) -> Vec<Entry> {
    let mut v: Vec<Entry> = base.to_vec();
    for op in ops {
        match op {
            VectorOp::Upsert(rows) => {
                for r in rows
                    .iter()
                    .filter(|r| r.namespace == ns && r.space_id == space_id)
                {
                    let e = Arc::new((r.hash.clone(), r.memory_id.clone(), r.v.clone()));
                    match v.iter().position(|x| x.0 == e.0) {
                        Some(i) => v[i] = e,
                        None => v.push(e),
                    }
                }
            }
            VectorOp::Forget {
                namespace,
                memory_id,
            } if namespace == ns => v.retain(|e| e.1 != *memory_id),
            VectorOp::Forget { .. } => {}
        }
    }
    v
}

fn advance(cache: &Mutex<Cache>, new: i64, ops: &[VectorOp]) {
    let mut c = cache.lock().unwrap_or_else(|p| p.into_inner());
    if c.0 != Some(new - 1) {
        return;
    }
    for ((ns, space_id), list) in &mut c.1 {
        if touches(ops, ns, space_id) {
            *list = Arc::new(overlay(list, ops, ns, space_id));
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

fn row_of(r: &Row) -> VectorRow {
    VectorRow {
        namespace: r.get(0),
        space_id: r.get(1),
        hash: r.get(2),
        memory_id: r.get(3),
        v: r.get(4),
    }
}

async fn ext_schema(c: &Client) -> Result<Option<String>, StoreError> {
    let rows = c.query(SELECT_EXT, &[]).await.map_err(store_error)?;
    Ok(rows.first().map(|r| r.get(0)))
}

/// Creates the vector tables on first use, choosing the mode once: `native`
/// when pgvector is (or can be) installed, else `portable`.
/// Uses legacy advisory-lock prefixes to coordinate with existing installations;
/// two servers booting at once therefore agree.
pub async fn ensure_vector_schema(store: &PostgresStore) -> Result<PgVectors, StoreError> {
    let backend = store.backend();
    let b = Arc::clone(&backend);
    let (mode, ext) = backend
        .transaction_result(|| async move {
            let c = b.active_client()?;
            let key = format!("nevermem:vectors:{}", b.schema());
            c.query(ADVISORY_XACT_LOCK, &[&key])
                .await
                .map_err(store_error)?;
            c.batch_execute(&format!("{CREATE_META}; {CREATE_SPACES}"))
                .await
                .map_err(store_error)?;
            let stored: Option<String> = c
                .query("select mode from vector_schema_version", &[])
                .await
                .map_err(store_error)?
                .first()
                .map(|r| r.get(0));
            let mut ext = ext_schema(&c).await?;
            let mode = match stored.as_deref() {
                Some("native") => VectorMode::Native,
                Some("portable") => VectorMode::Portable,
                Some(other) => {
                    return Err(StoreError::message(format!(
                        "unknown PostgreSQL vector mode {other}"
                    )));
                }
                None => {
                    if ext.is_none() {
                        // Extensions are per database, so two schemas creating
                        // it at once would race; the loser would fall back to
                        // portable for good.
                        c.query(ADVISORY_XACT_LOCK, &[&"nevermem:vectors:extension"])
                            .await
                            .map_err(store_error)?;
                        ext = ext_schema(&c).await?;
                    }
                    if ext.is_none() {
                        // A managed database may refuse CREATE EXTENSION; the
                        // savepoint keeps that refusal from aborting the boot.
                        c.batch_execute("savepoint nevermem_vector").await.map_err(store_error)?;
                        let made = c
                            .batch_execute("create extension if not exists vector schema public")
                            .await;
                        let undo = if made.is_ok() {
                            "release savepoint nevermem_vector"
                        } else {
                            "rollback to savepoint nevermem_vector"
                        };
                        c.batch_execute(undo).await.map_err(store_error)?;
                        ext = ext_schema(&c).await?;
                    }
                    let (mode, ty) = match &ext {
                        Some(s) => (VectorMode::Native, format!("{}.vector", quote(s))),
                        None => (VectorMode::Portable, "real[]".to_owned()),
                    };
                    c.batch_execute(&format!(
                        "create table if not exists vectors (namespace text not null, space_id text not null references vector_spaces, \
                         hash text not null, memory_id text not null, embedding {ty} not null, primary key (namespace, space_id, hash)); \
                         create index if not exists vectors_ns_space_id on vectors (namespace, space_id, memory_id)"
                    ))
                    .await
                    .map_err(store_error)?;
                    c.execute(
                        "insert into vector_schema_version(singleton, version, mode) values (true, $1, $2)",
                        &[&VECTOR_SCHEMA_VERSION, &mode.as_str()],
                    )
                    .await
                    .map_err(store_error)?;
                    mode
                }
            };
            if mode == VectorMode::Native && ext.is_none() {
                return Err(StoreError::message(
                    "the vectors table is pgvector-typed but the vector extension is not installed",
                ));
            }
            Ok((mode, ext.map(|s| quote(&s)).unwrap_or_default()))
        })
        .await?;
    Ok(PgVectors {
        backend,
        mode,
        ext,
        cache: Arc::new(Mutex::new((None, HashMap::new()))),
    })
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

    pub async fn space_status(&self, ns: &str, space_id: &str) -> Result<SpaceStatus, StoreError> {
        let rows = self
            .query(
                "select s.space_id, s.model, s.dimensions, s.revision from vector_spaces s \
                 where exists (select 1 from vectors v where v.namespace = $1 and v.space_id = s.space_id) \
                 order by s.space_id",
                &[&ns],
            )
            .await?;
        let spaces: Vec<SpaceHeader> = rows
            .iter()
            .map(|r| SpaceHeader {
                id: r.get(0),
                model: r.get(1),
                dimensions: u32::try_from(r.get::<_, i32>(2)).unwrap_or(0),
                revision: r.get(3),
            })
            .collect();
        Ok(SpaceStatus {
            configured_present: spaces.iter().any(|s| s.id == space_id),
            other_spaces: spaces.into_iter().filter(|s| s.id != space_id).collect(),
        })
    }

    pub async fn upsert(
        &self,
        space: &SpaceHeader,
        rows: Vec<VectorRow>,
    ) -> Result<(), StoreError> {
        let dims = space.dimensions as usize;
        if let Some(bad) = rows
            .iter()
            .find(|r| r.space_id != space.id || r.v.len() != dims)
        {
            return Err(StoreError::message(format!(
                "vector for {} has {} dimensions in {} and the space {} is {}",
                bad.memory_id,
                bad.v.len(),
                bad.space_id,
                space.id,
                space.dimensions
            )));
        }
        if rows.is_empty() {
            return Ok(());
        }
        let dims = i32::try_from(space.dimensions).unwrap_or(i32::MAX);
        let sql = format!(
            "insert into vectors(namespace, space_id, hash, memory_id, embedding) \
             values ($1, $2, $3, $4, $5::real[]{}) on conflict (namespace, space_id, hash) \
             do update set memory_id = excluded.memory_id, embedding = excluded.embedding",
            self.cast()
        );
        let b = Arc::clone(&self.backend);
        let cache = Arc::clone(&self.cache);
        self.backend
            .transaction_result(|| async move {
                let c = b.active_client()?;
                c.execute(
                    "insert into vector_spaces(space_id, model, dimensions, revision) values ($1, $2, $3, $4) \
                     on conflict (space_id) do update set model = excluded.model, \
                     dimensions = excluded.dimensions, revision = excluded.revision",
                    &[&space.id, &space.model, &dims, &space.revision],
                )
                .await
                .map_err(store_error)?;
                let stmt = c.prepare(&sql).await.map_err(store_error)?;
                for r in &rows {
                    c.execute(&stmt, &[&r.namespace, &r.space_id, &r.hash, &r.memory_id, &r.v])
                        .await
                        .map_err(store_error)?;
                }
                let new: i64 = c.query_one(BUMP, &[]).await.map_err(store_error)?.get(0);
                b.mark_dirty(false);
                b.push_vector_op(VectorOp::Upsert(rows.clone()));
                b.after_commit(move || advance(&cache, new, &[VectorOp::Upsert(rows)]));
                Ok(())
            })
            .await
    }

    pub async fn lookup(
        &self,
        ns: &str,
        space_id: &str,
        hashes: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        let rows = self
            .query(
                &format!("{COLUMNS} where namespace = $1 and space_id = $2 and hash = any($3)"),
                &[&ns, &space_id, &hashes],
            )
            .await?;
        Ok(rows.iter().map(row_of).collect())
    }

    async fn loaded(&self, ns: &str, space_id: &str) -> Result<Loaded, StoreError> {
        let ops = self.backend.vector_ops();
        let base = detached(self.committed(ns, space_id)).await?;
        if touches(&ops, ns, space_id) {
            return Ok(Arc::new(overlay(&base, &ops, ns, space_id)));
        }
        Ok(base)
    }

    async fn committed(&self, ns: &str, space_id: &str) -> Result<Loaded, StoreError> {
        let rev: i64 = self
            .query("select revision from vector_schema_version", &[])
            .await?
            .first()
            .map(|r| r.get(0))
            .ok_or_else(|| StoreError::message("PostgreSQL vector metadata is missing"))?;
        let key = (ns.to_owned(), space_id.to_owned());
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
        let rows = self
            .query(
                "select hash, memory_id, embedding::real[] from vectors where namespace = $1 and space_id = $2",
                &[&ns, &space_id],
            )
            .await?;
        let rows: Loaded = Arc::new(
            rows.iter()
                .map(|r| Arc::new((r.get(0), r.get(1), r.get(2))))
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
        namespaces: &[String],
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        if self.mode == VectorMode::Native {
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
                        "select memory_id, 1 - ({op}) from vectors where namespace = any($2) \
                         and space_id = $3 order by {op}, memory_id limit $4"
                    ),
                    &[&q, &namespaces, &space_id, &limit],
                )
                .await?;
            return Ok(rows
                .iter()
                .map(|r| ScoredRow {
                    memory_id: r.get(0),
                    score: r.get(1),
                })
                .collect());
        }
        let mut scored = Vec::new();
        for ns in namespaces {
            for e in self.loaded(ns, space_id).await?.iter() {
                scored.push(ScoredRow {
                    memory_id: e.1.clone(),
                    score: cosine(query, &e.2),
                });
            }
        }
        rank(&mut scored, limit);
        Ok(scored)
    }

    pub async fn forget(&self, ns: &str, memory_id: &str) -> Result<(), StoreError> {
        let b = Arc::clone(&self.backend);
        let cache = Arc::clone(&self.cache);
        let (ns, id) = (ns.to_owned(), memory_id.to_owned());
        self.backend
            .transaction_result(|| async move {
                let c = b.active_client()?;
                let n = c
                    .execute(
                        "delete from vectors where namespace = $1 and memory_id = $2",
                        &[&ns, &id],
                    )
                    .await
                    .map_err(store_error)?;
                if n > 0 {
                    let new: i64 = c.query_one(BUMP, &[]).await.map_err(store_error)?.get(0);
                    b.mark_dirty(false);
                    let op = VectorOp::Forget {
                        namespace: ns.clone(),
                        memory_id: id.clone(),
                    };
                    b.push_vector_op(op.clone());
                    b.after_commit(move || advance(&cache, new, &[op]));
                }
                Ok(())
            })
            .await
    }

    pub async fn count(&self, ns: &str, space_id: &str) -> Result<u64, StoreError> {
        let rows = self
            .query(
                "select count(*) from vectors where namespace = $1 and space_id = $2",
                &[&ns, &space_id],
            )
            .await?;
        Ok(rows
            .first()
            .map_or(0, |r| u64::try_from(r.get::<_, i64>(0)).unwrap_or(0)))
    }

    pub async fn iter(
        &self,
        ns: &str,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        let after = after.unwrap_or_default();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .query(
                &format!(
                    "{COLUMNS} where namespace = $1 and space_id = $2 and hash collate \"C\" > $3 \
                     order by hash collate \"C\" limit $4"
                ),
                &[&ns, &space_id, &after, &limit],
            )
            .await?;
        Ok(rows.iter().map(row_of).collect())
    }

    pub async fn layout(&self) -> Result<Vec<(String, SpaceHeader)>, StoreError> {
        let rows = self
            .query(
                "select distinct v.namespace, s.space_id, s.model, s.dimensions, s.revision \
                 from vectors v join vector_spaces s on s.space_id = v.space_id \
                 order by v.namespace, s.space_id",
                &[],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.get(0),
                    SpaceHeader {
                        id: r.get(1),
                        model: r.get(2),
                        dimensions: u32::try_from(r.get::<_, i32>(3)).unwrap_or(0),
                        revision: r.get(4),
                    },
                )
            })
            .collect())
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        let rows = self
            .query("select revision::text from vector_schema_version", &[])
            .await?;
        let rev: String = rows
            .first()
            .map(|r| r.get(0))
            .ok_or_else(|| StoreError::message("PostgreSQL vector metadata is missing"))?;
        Ok(format!("{}:v{rev}", self.backend.identity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(ns: &str, hash: &str, id: &str, x: f32) -> VectorRow {
        VectorRow {
            namespace: ns.to_owned(),
            space_id: "s".to_owned(),
            hash: hash.to_owned(),
            memory_id: id.to_owned(),
            v: vec![x],
        }
    }

    fn ids(list: &[Entry]) -> Vec<(String, String, f32)> {
        list.iter()
            .map(|e| (e.0.clone(), e.1.clone(), e.2[0]))
            .collect()
    }

    #[test]
    fn overlay_replaces_by_hash_appends_new_and_forgets_by_memory_in_namespace() {
        let base: Vec<Entry> = vec![
            Arc::new(("h1".to_owned(), "m1".to_owned(), vec![1.0])),
            Arc::new(("h2".to_owned(), "m2".to_owned(), vec![2.0])),
        ];
        let ops = [
            VectorOp::Upsert(vec![
                row("a", "h1", "m9", 9.0),
                row("a", "h3", "m3", 3.0),
                row("b", "h4", "m4", 4.0),
            ]),
            VectorOp::Forget {
                namespace: "a".to_owned(),
                memory_id: "m2".to_owned(),
            },
            VectorOp::Forget {
                namespace: "b".to_owned(),
                memory_id: "m3".to_owned(),
            },
        ];
        assert!(
            touches(&ops, "a", "s") && touches(&ops, "b", "s") && !touches(&ops[..1], "c", "s")
        );
        assert_eq!(
            ids(&overlay(&base, &ops, "a", "s")),
            vec![
                ("h1".to_owned(), "m9".to_owned(), 9.0),
                ("h3".to_owned(), "m3".to_owned(), 3.0)
            ]
        );
    }

    #[test]
    fn advance_moves_only_a_cache_one_revision_behind() {
        let base: Loaded = Arc::new(vec![Arc::new((
            "h1".to_owned(),
            "m1".to_owned(),
            vec![1.0],
        ))]);
        let key = ("a".to_owned(), "s".to_owned());
        let cache = Mutex::new((Some(4), HashMap::from([(key.clone(), Arc::clone(&base))])));
        let ops = [VectorOp::Upsert(vec![row("a", "h2", "m2", 2.0)])];
        advance(&cache, 7, &ops);
        assert_eq!(cache.lock().unwrap_or_else(|p| p.into_inner()).0, Some(4));
        advance(&cache, 5, &ops);
        let c = cache.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(c.0, Some(5));
        assert_eq!(c.1.get(&key).map(|l| l.len()), Some(2));
    }
}
