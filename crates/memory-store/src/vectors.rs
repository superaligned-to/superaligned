//! The vector port: embeddings kept in the database next to the memories,
//! one row per (namespace, space, content hash). The filesystem backend has
//! no arm here; it keeps its `vectors.jsonl` sidecars in the service.

use crate::port::StoreError;
use crate::postgres_vectors::PgVectors;
use crate::sqlite::SqliteVectors;

/// An embedding space as stored: the id is `model@dimensions[+revision]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceHeader {
    pub id: String,
    pub model: String,
    pub dimensions: u32,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VectorRow {
    pub namespace: String,
    pub space_id: String,
    pub hash: String,
    pub memory_id: String,
    pub v: Vec<f32>,
}

/// What a namespace holds: rows in the configured space, and the other
/// spaces it still has rows in (a search must refuse those, not mix them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceStatus {
    pub configured_present: bool,
    pub other_spaces: Vec<SpaceHeader>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredRow {
    pub memory_id: String,
    pub score: f64,
}

pub enum AnyVectorStore {
    Postgres(PgVectors),
    Sqlite(SqliteVectors),
}

impl AnyVectorStore {
    pub async fn space_status(&self, ns: &str, space_id: &str) -> Result<SpaceStatus, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.space_status(ns, space_id).await,
            AnyVectorStore::Sqlite(s) => s.space_status(ns, space_id).await,
        }
    }

    /// Inserts or replaces rows by (namespace, space, hash); every row must be
    /// in `space` and carry its dimensionality.
    pub async fn upsert(
        &self,
        space: &SpaceHeader,
        rows: Vec<VectorRow>,
    ) -> Result<(), StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.upsert(space, rows).await,
            AnyVectorStore::Sqlite(s) => s.upsert(space, rows).await,
        }
    }

    pub async fn lookup(
        &self,
        ns: &str,
        space_id: &str,
        hashes: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.lookup(ns, space_id, hashes).await,
            AnyVectorStore::Sqlite(s) => s.lookup(ns, space_id, hashes).await,
        }
    }

    /// Exact cosine over every row of `space_id` in `namespaces`, best first,
    /// ties broken by memory id.
    pub async fn search(
        &self,
        namespaces: &[String],
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.search(namespaces, space_id, query, limit).await,
            AnyVectorStore::Sqlite(s) => s.search(namespaces, space_id, query, limit).await,
        }
    }

    /// Drops every row of one memory in a namespace, across spaces.
    pub async fn forget(&self, ns: &str, memory_id: &str) -> Result<(), StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.forget(ns, memory_id).await,
            AnyVectorStore::Sqlite(s) => s.forget(ns, memory_id).await,
        }
    }

    pub async fn count(&self, ns: &str, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.count(ns, space_id).await,
            AnyVectorStore::Sqlite(s) => s.count(ns, space_id).await,
        }
    }

    /// One page of rows ordered by hash, starting after `after`; the cursor a
    /// resumable copy needs.
    pub async fn iter(
        &self,
        ns: &str,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.iter(ns, space_id, after, limit).await,
            AnyVectorStore::Sqlite(s) => s.iter(ns, space_id, after, limit).await,
        }
    }

    /// Every (namespace, space) that holds at least one row.
    pub async fn layout(&self) -> Result<Vec<(String, SpaceHeader)>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.layout().await,
            AnyVectorStore::Sqlite(s) => s.layout().await,
        }
    }

    /// Changes after every vector mutation and only then.
    pub async fn revision(&self) -> Result<String, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.revision().await,
            AnyVectorStore::Sqlite(s) => s.revision().await,
        }
    }
}

#[must_use]
pub fn encode_f32le(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn decode_f32le(buf: &[u8]) -> Result<Vec<f32>, StoreError> {
    if !buf.len().is_multiple_of(4) {
        return Err(StoreError::message(
            "stored vector is not a whole number of f32 values",
        ));
    }
    Ok(buf
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

/// Accumulated in f64 so the ranking matches the sidecar's exact cosine for
/// f32-origin vectors.
#[must_use]
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// `v` scaled to unit length; a zero vector stays zero, so its dot with
/// anything is 0, as its cosine is.
#[must_use]
pub fn normalized(v: &[f32]) -> Vec<f32> {
    let norm = v
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 {
        return v.to_vec();
    }
    v.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
}

const LANES: usize = 16;

/// The dot product of two unit vectors, which is their cosine. Independent
/// accumulators let the loop vectorize; the lane order is fixed, so the score
/// is the same on every run.
#[must_use]
pub fn unit_dot(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut acc = [0.0_f32; LANES];
    let (xa, ya) = (a.chunks_exact(LANES), b.chunks_exact(LANES));
    let rest: f32 = xa
        .remainder()
        .iter()
        .zip(ya.remainder())
        .map(|(x, y)| x * y)
        .sum();
    for (x, y) in xa.zip(ya) {
        for ((s, x), y) in acc.iter_mut().zip(x).zip(y) {
            *s += x * y;
        }
    }
    f64::from(acc.iter().sum::<f32>() + rest)
}

pub(crate) type Entry = std::sync::Arc<(String, String, Vec<f32>)>;

#[derive(Clone, Debug)]
pub(crate) enum VectorOp {
    Upsert(Vec<VectorRow>),
    Forget {
        namespace: String,
        memory_id: String,
    },
}

pub(crate) fn touches(ops: &[VectorOp], ns: &str, space_id: &str) -> bool {
    ops.iter().any(|op| match op {
        VectorOp::Upsert(rows) => rows
            .iter()
            .any(|r| r.namespace == ns && r.space_id == space_id),
        VectorOp::Forget { namespace, .. } => namespace == ns,
    })
}

/// A cached (namespace, space) list with `ops` applied; upserted rows are
/// already unit length.
pub(crate) fn overlay(base: &[Entry], ops: &[VectorOp], ns: &str, space_id: &str) -> Vec<Entry> {
    let mut v: Vec<Entry> = base.to_vec();
    let mut at: std::collections::HashMap<String, usize> = v
        .iter()
        .enumerate()
        .map(|(i, e)| (e.0.clone(), i))
        .collect();
    for op in ops {
        match op {
            VectorOp::Upsert(rows) => {
                for r in rows
                    .iter()
                    .filter(|r| r.namespace == ns && r.space_id == space_id)
                {
                    let e = std::sync::Arc::new((r.hash.clone(), r.memory_id.clone(), r.v.clone()));
                    match at.get(&r.hash) {
                        Some(&i) => v[i] = e,
                        None => {
                            at.insert(r.hash.clone(), v.len());
                            v.push(e);
                        }
                    }
                }
            }
            VectorOp::Forget {
                namespace,
                memory_id,
            } if namespace == ns => {
                v.retain(|e| e.1 != *memory_id);
                at = v
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.0.clone(), i))
                    .collect();
            }
            VectorOp::Forget { .. } => {}
        }
    }
    v
}

/// Normalizes rows on their way into a store, so every stored vector is unit
/// length and a search is one dot product per row.
pub(crate) fn unit_rows(rows: Vec<VectorRow>) -> Vec<VectorRow> {
    rows.into_iter()
        .map(|r| VectorRow {
            v: normalized(&r.v),
            ..r
        })
        .collect()
}

/// Exact cosine of `query` over cached unit rows, best first.
pub(crate) fn score_unit<'a>(
    query: &[f32],
    rows: impl Iterator<Item = &'a Entry>,
    out: &mut Vec<ScoredRow>,
) {
    let q = normalized(query);
    out.extend(rows.map(|e| ScoredRow {
        memory_id: e.1.clone(),
        score: unit_dot(&q, &e.2),
    }));
}

pub(crate) fn rank(scored: &mut Vec<ScoredRow>, limit: usize) {
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.memory_id.cmp(&b.memory_id))
    });
    scored.truncate(limit);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_blobs_round_trip_little_endian() {
        let v = [0.001_181_194_f32, -1.5, 0.0, f32::MAX];
        let buf = encode_f32le(&v);
        assert_eq!(buf.len(), 16);
        assert_eq!(&buf[4..8], &(-1.5_f32).to_le_bytes());
        assert_eq!(decode_f32le(&buf).ok(), Some(v.to_vec()));
        assert!(decode_f32le(&buf[..3]).is_err());
    }

    #[test]
    fn ranking_is_score_then_id() {
        let mut s = vec![
            ScoredRow {
                memory_id: "b".into(),
                score: 0.5,
            },
            ScoredRow {
                memory_id: "a".into(),
                score: 0.5,
            },
            ScoredRow {
                memory_id: "c".into(),
                score: 0.9,
            },
        ];
        rank(&mut s, 2);
        let ids: Vec<&str> = s.iter().map(|r| r.memory_id.as_str()).collect();
        assert_eq!(ids, ["c", "a"]);
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-12);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    }
}
