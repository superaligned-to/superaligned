//! The vector port: embeddings kept in the database next to the memories,
//! one row per (namespace, space, content hash).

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

    pub async fn drop_space(&self, ns: &str, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.drop_space(ns, space_id).await,
            AnyVectorStore::Sqlite(s) => s.drop_space(ns, space_id).await,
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
    let ((ca, ra), (cb, rb)) = (a.as_chunks::<LANES>(), b.as_chunks::<LANES>());
    let rest: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    for (x, y) in ca.iter().zip(cb) {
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

/// A cached (namespace, space) list with `ops` applied, rows unit length.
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
                    let e = std::sync::Arc::new((
                        r.hash.clone(),
                        r.memory_id.clone(),
                        normalized(&r.v),
                    ));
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

const PARALLEL_MIN_ROWS: usize = 16_384;
const MAX_SCAN_THREADS: usize = 8;

struct Worst(ScoredRow);

impl PartialEq for Worst {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Worst {}

impl PartialOrd for Worst {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Worst {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .0
            .score
            .partial_cmp(&self.0.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| self.0.memory_id.cmp(&other.0.memory_id))
    }
}

fn outranks(score: f64, id: &str, worst: &ScoredRow) -> bool {
    score > worst.score || (score == worst.score && id < worst.memory_id.as_str())
}

fn scan(q: &[f32], rows: &[Entry], limit: usize) -> Vec<ScoredRow> {
    let mut heap: std::collections::BinaryHeap<Worst> =
        std::collections::BinaryHeap::with_capacity(limit + 1);
    for e in rows {
        let score = unit_dot(q, &e.2);
        let keep = heap.len() < limit || heap.peek().is_some_and(|w| outranks(score, &e.1, &w.0));
        if keep {
            if heap.len() == limit {
                heap.pop();
            }
            heap.push(Worst(ScoredRow {
                memory_id: e.1.clone(),
                score,
            }));
        }
    }
    heap.into_iter().map(|w| w.0).collect()
}

/// The `limit` best rows by exact cosine of `query` over cached unit rows,
/// best first, ties broken by memory id. Large sets are scanned on several
/// threads, each keeping only its own best `limit`.
pub(crate) fn top_unit(query: &[f32], rows: &[Entry], limit: usize) -> Vec<ScoredRow> {
    let q = normalized(query);
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_SCAN_THREADS);
    let mut best = if rows.len() < PARALLEL_MIN_ROWS || threads < 2 {
        scan(&q, rows, limit)
    } else {
        let size = rows.len().div_ceil(threads);
        std::thread::scope(|s| {
            let parts: Vec<_> = rows
                .chunks(size)
                .map(|chunk| s.spawn(|| scan(&q, chunk, limit)))
                .collect();
            parts
                .into_iter()
                .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect::<Vec<_>>()
        })
    };
    rank(&mut best, limit);
    best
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

    fn entries(n: usize, dims: usize) -> Vec<Entry> {
        let mut state = 7_u64;
        (0..n)
            .map(|i| {
                let v: Vec<f32> = (0..dims)
                    .map(|_| {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1_442_695_040_888_963_407);
                        ((state >> 60) as f32) - 8.0
                    })
                    .collect();
                std::sync::Arc::new((format!("h{i}"), format!("m{i:05}"), normalized(&v)))
            })
            .collect()
    }

    fn full_sort(q: &[f32], rows: &[Entry], limit: usize) -> Vec<ScoredRow> {
        let q = normalized(q);
        let mut all: Vec<ScoredRow> = rows
            .iter()
            .map(|e| ScoredRow {
                memory_id: e.1.clone(),
                score: unit_dot(&q, &e.2),
            })
            .collect();
        rank(&mut all, limit);
        all
    }

    #[test]
    fn the_bounded_scan_matches_a_full_sort_below_and_above_the_parallel_threshold() {
        let q = [1.0, -2.0, 3.0, 0.5, -1.0, 2.0];
        for n in [300, PARALLEL_MIN_ROWS + 4_000] {
            let rows = entries(n, 6);
            for limit in [1, 7, 64] {
                assert_eq!(
                    top_unit(&q, &rows, limit),
                    full_sort(&q, &rows, limit),
                    "n={n} limit={limit}"
                );
            }
        }
    }

    #[test]
    fn a_limit_larger_than_the_set_returns_every_row_in_rank_order() {
        let q = [0.3, 0.1, -0.7, 1.0, 0.0, 0.2];
        let rows = entries(40, 6);
        assert_eq!(top_unit(&q, &rows, 100), full_sort(&q, &rows, 100));
    }
}
