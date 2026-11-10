use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rusqlite::Row;

use super::{Bump, Db};
use crate::port::StoreError;
use crate::vectors::{
    Entry, ScoredRow, SpaceHeader, SpaceStatus, VectorOp, VectorRow, decode_f32le, encode_f32le,
    normalized, overlay, rank, score_unit, touches,
};

const VECTORS: Bump = Bump {
    projection: false,
    vectors: true,
    changed: None,
};

type Loaded = Arc<Vec<Entry>>;
type Cache = (String, HashMap<(String, String), Loaded>);

/// Search is exact, over the vectors of each (namespace, space) cached in
/// process. This process's own writes patch the cache in place; a revision
/// moved by anyone else drops it.
#[derive(Clone)]
pub struct SqliteVectors {
    db: Arc<Db>,
    pub(super) cache: Arc<Mutex<Cache>>,
}

fn vector_revision(tx: &rusqlite::Transaction<'_>) -> Result<i64, StoreError> {
    Ok(tx.query_row(
        "select vector_revision from schema_version where singleton = 1",
        [],
        |r| r.get(0),
    )?)
}

fn row_of(row: &Row<'_>) -> Result<VectorRow, StoreError> {
    Ok(VectorRow {
        namespace: row.get(0)?,
        space_id: row.get(1)?,
        hash: row.get(2)?,
        memory_id: row.get(3)?,
        v: decode_f32le(&row.get::<_, Vec<u8>>(4)?)?,
    })
}

impl SqliteVectors {
    pub(crate) fn new(db: Arc<Db>) -> Self {
        Self {
            db,
            cache: Arc::new(Mutex::new((String::new(), HashMap::new()))),
        }
    }

    pub async fn space_status(&self, ns: &str, space_id: &str) -> Result<SpaceStatus, StoreError> {
        let (ns, space_id) = (ns.to_owned(), space_id.to_owned());
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "select s.space_id, s.model, s.dimensions, s.revision from vector_spaces s \
                     where exists (select 1 from vectors v where v.namespace = ?1 and v.space_id = s.space_id) \
                     order by s.space_id",
                )?;
                let spaces = stmt
                    .query_map([&ns], |r| {
                        Ok(SpaceHeader {
                            id: r.get(0)?,
                            model: r.get(1)?,
                            dimensions: r.get(2)?,
                            revision: r.get(3)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let configured_present = spaces.iter().any(|s| s.id == space_id);
                Ok(SpaceStatus {
                    configured_present,
                    other_spaces: spaces.into_iter().filter(|s| s.id != space_id).collect(),
                })
            })
            .await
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
        let space = space.clone();
        let op = VectorOp::Upsert(rows.clone());
        let pre = self
            .db
            .mutate(move |tx| {
                let pre = vector_revision(tx)?;
                tx.execute(
                    "insert into vector_spaces(space_id, model, dimensions, revision) values (?1, ?2, ?3, ?4) \
                     on conflict(space_id) do update set model = excluded.model, \
                     dimensions = excluded.dimensions, revision = excluded.revision",
                    (&space.id, &space.model, space.dimensions, &space.revision),
                )?;
                let mut stmt = tx.prepare(
                    "insert into vectors(namespace, space_id, hash, memory_id, embedding) \
                     values (?1, ?2, ?3, ?4, ?5) on conflict(namespace, space_id, hash) \
                     do update set memory_id = excluded.memory_id, embedding = excluded.embedding",
                )?;
                for r in &rows {
                    stmt.execute((&r.namespace, &r.space_id, &r.hash, &r.memory_id, encode_f32le(&r.v)))?;
                }
                Ok((pre, Some(VECTORS)))
            })
            .await?;
        self.advance(pre, &op);
        Ok(())
    }

    fn advance(&self, pre: i64, op: &VectorOp) {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.0 != format!("{}:{pre}", self.db.identity) {
            return;
        }
        let ops = std::slice::from_ref(op);
        for ((ns, space_id), list) in &mut cache.1 {
            if touches(ops, ns, space_id) {
                *list = Arc::new(overlay(list, ops, ns, space_id));
            }
        }
        cache.0 = format!("{}:{}", self.db.identity, pre + 1);
    }

    pub async fn lookup(
        &self,
        ns: &str,
        space_id: &str,
        hashes: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        let (ns, space_id, hashes) = (ns.to_owned(), space_id.to_owned(), hashes.to_vec());
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "select namespace, space_id, hash, memory_id, embedding from vectors \
                     where namespace = ?1 and space_id = ?2 and hash = ?3",
                )?;
                let mut out = Vec::new();
                for h in &hashes {
                    let mut rows = stmt.query((&ns, &space_id, h))?;
                    if let Some(row) = rows.next()? {
                        out.push(row_of(row)?);
                    }
                }
                Ok(out)
            })
            .await
    }

    async fn loaded(&self, ns: &str, space_id: &str) -> Result<Loaded, StoreError> {
        let rev = self.revision().await?;
        let key = (ns.to_owned(), space_id.to_owned());
        {
            let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if cache.0 != rev {
                *cache = (rev.clone(), HashMap::new());
            }
            if let Some(hit) = cache.1.get(&key) {
                return Ok(Arc::clone(hit));
            }
        }
        let (n, s) = key.clone();
        let rows = self
            .db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "select hash, memory_id, embedding from vectors where namespace = ?1 and space_id = ?2",
                )?;
                let mut rows = stmt.query((&n, &s))?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    let v = normalized(&decode_f32le(&row.get::<_, Vec<u8>>(2)?)?);
                    out.push(Arc::new((row.get::<_, String>(0)?, row.get::<_, String>(1)?, v)));
                }
                Ok(out)
            })
            .await?;
        let rows = Arc::new(rows);
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.0 == rev {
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
        let mut scored = Vec::new();
        for ns in namespaces {
            score_unit(query, self.loaded(ns, space_id).await?.iter(), &mut scored);
        }
        rank(&mut scored, limit);
        Ok(scored)
    }

    pub async fn forget(&self, ns: &str, memory_id: &str) -> Result<(), StoreError> {
        let op = VectorOp::Forget {
            namespace: ns.to_owned(),
            memory_id: memory_id.to_owned(),
        };
        let (ns, id) = (ns.to_owned(), memory_id.to_owned());
        let pre = self
            .db
            .mutate(move |tx| {
                let pre = vector_revision(tx)?;
                let n = tx.execute(
                    "delete from vectors where namespace = ?1 and memory_id = ?2",
                    (&ns, &id),
                )?;
                Ok(((n > 0).then_some(pre), (n > 0).then_some(VECTORS)))
            })
            .await?;
        if let Some(pre) = pre {
            self.advance(pre, &op);
        }
        Ok(())
    }

    pub async fn drop_space(&self, ns: &str, space_id: &str) -> Result<u64, StoreError> {
        let (ns, space_id) = (ns.to_owned(), space_id.to_owned());
        self.db
            .mutate(move |tx| {
                let n = tx.execute(
                    "delete from vectors where namespace = ?1 and space_id = ?2",
                    (&ns, &space_id),
                )?;
                Ok((n as u64, (n > 0).then_some(VECTORS)))
            })
            .await
    }

    pub async fn count(&self, ns: &str, space_id: &str) -> Result<u64, StoreError> {
        let (ns, space_id) = (ns.to_owned(), space_id.to_owned());
        self.db
            .call(move |conn| {
                let n: i64 = conn.query_row(
                    "select count(*) from vectors where namespace = ?1 and space_id = ?2",
                    (&ns, &space_id),
                    |r| r.get(0),
                )?;
                Ok(u64::try_from(n).unwrap_or(0))
            })
            .await
    }

    pub async fn iter(
        &self,
        ns: &str,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        let (ns, space_id) = (ns.to_owned(), space_id.to_owned());
        let after = after.unwrap_or_default().to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "select namespace, space_id, hash, memory_id, embedding from vectors \
                     where namespace = ?1 and space_id = ?2 and hash > ?3 order by hash limit ?4",
                )?;
                let mut rows = stmt.query((&ns, &space_id, &after, limit))?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push(row_of(row)?);
                }
                Ok(out)
            })
            .await
    }

    pub async fn layout(&self) -> Result<Vec<(String, SpaceHeader)>, StoreError> {
        self.db
            .call(|conn| {
                let mut stmt = conn.prepare(
                    "select distinct v.namespace, s.space_id, s.model, s.dimensions, s.revision \
                     from vectors v join vector_spaces s on s.space_id = v.space_id \
                     order by v.namespace, s.space_id",
                )?;
                let out = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            SpaceHeader {
                                id: r.get(1)?,
                                model: r.get(2)?,
                                dimensions: r.get(3)?,
                                revision: r.get(4)?,
                            },
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(out)
            })
            .await
    }

    pub async fn revision(&self) -> Result<String, StoreError> {
        self.db.counter("vector_revision").await
    }
}
