//! The vector port: embeddings kept in the graph's schema, one row per
//! (space, owner). A vector belongs to a node or to a source turn; a space
//! records its model, dimensionality and distance when it is created and
//! never changes afterwards.

use std::fmt;

use crate::store::port::StoreError;
use crate::store::postgres_vectors::PgVectors;

/// The distance every space ranks by.
pub const DISTANCE: &str = "cosine";

/// What a vector belongs to: a node of the graph, or a source turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    Node,
    Turn,
}

impl Owner {
    pub(crate) fn column(self) -> &'static str {
        match self {
            Owner::Node => "node_id",
            Owner::Turn => "turn_id",
        }
    }
}

/// An embedding space as stored: the engine names its own
/// `model@dimensions[+revision]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceHeader {
    pub id: String,
    pub model: String,
    pub dimensions: u32,
    pub revision: Option<String>,
}

/// One owner's vector in one space. `hash` is the hash of the text the
/// vector was made from, and `None` when the caller supplied the vector.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorRow {
    pub owner: Owner,
    pub space_id: String,
    pub hash: Option<String>,
    pub memory_id: String,
    pub v: Vec<f32>,
}

/// What an owner kind holds: rows in the configured space, and the other
/// spaces it still has rows in (a search must refuse those, not mix them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceStatus {
    pub configured_present: bool,
    pub other_spaces: Vec<SpaceHeader>,
}

/// Why a vector write was refused.
#[derive(Debug)]
pub enum VectorError {
    /// The vector cannot be stored in the space it names: it is the wrong
    /// length, is not finite, or has zero norm.
    Invalid(String),
    /// The space exists with another model, dimensionality or revision.
    Space(String),
    /// The node the vector belongs to does not exist.
    NoNode(String),
    Store(StoreError),
}

impl fmt::Display for VectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VectorError::Invalid(msg) | VectorError::Space(msg) | VectorError::NoNode(msg) => {
                f.write_str(msg)
            }
            VectorError::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for VectorError {}

impl From<StoreError> for VectorError {
    fn from(err: StoreError) -> Self {
        VectorError::Store(err)
    }
}

impl From<VectorError> for StoreError {
    fn from(err: VectorError) -> Self {
        match err {
            VectorError::Store(err) => err,
            other => StoreError::message(other.to_string()),
        }
    }
}

/// Refuses a vector a space of `dims` dimensions cannot rank: one of another
/// length, and one whose norm is not finite or is zero, which covers a NaN
/// or infinite value.
pub fn check_vector(v: &[f32], dims: u32) -> Result<(), String> {
    if v.len() != dims as usize {
        return Err(format!("has {} dimensions, not {dims}", v.len()));
    }
    let norm: f32 = v.iter().map(|x| x * x).sum();
    if !norm.is_finite() {
        return Err("is not finite".to_owned());
    }
    if norm == 0.0 {
        return Err("has zero norm".to_owned());
    }
    Ok(())
}

pub(crate) fn check_rows(space: &SpaceHeader, rows: &[VectorRow]) -> Result<(), VectorError> {
    for r in rows {
        if r.space_id != space.id {
            return Err(VectorError::Invalid(format!(
                "vector for {} names the space {}, not {}",
                r.memory_id, r.space_id, space.id
            )));
        }
        check_vector(&r.v, space.dimensions).map_err(|why| {
            VectorError::Invalid(format!(
                "vector for {} in the space {} {why}",
                r.memory_id, space.id
            ))
        })?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredRow {
    pub memory_id: String,
    pub score: f64,
}

pub enum AnyVectorStore {
    Postgres(PgVectors),
}

impl AnyVectorStore {
    pub async fn space_status(
        &self,
        owner: Owner,
        space_id: &str,
    ) -> Result<SpaceStatus, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.space_status(owner, space_id).await,
        }
    }

    /// The space as it was created, or `None` when no write has named it.
    pub async fn space(&self, space_id: &str) -> Result<Option<SpaceHeader>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.space(space_id).await,
        }
    }

    /// Writes each row as its owner's vector in `space`, replacing the one the
    /// owner holds there. The first write to name a space creates it.
    ///
    /// # Errors
    ///
    /// Refuses, before any statement runs, a row that names another space or
    /// whose vector `space` cannot rank; a space that exists with another
    /// model, dimensionality or revision; and a node vector whose node does
    /// not exist. A refused write stores nothing.
    pub async fn upsert(
        &self,
        space: &SpaceHeader,
        rows: Vec<VectorRow>,
    ) -> Result<(), VectorError> {
        match self {
            AnyVectorStore::Postgres(s) => s.upsert(space, rows).await,
        }
    }

    /// The rows the named owners hold in `space_id`.
    pub async fn lookup(
        &self,
        owner: Owner,
        space_id: &str,
        ids: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.lookup(owner, space_id, ids).await,
        }
    }

    /// Exact cosine over every row of `space_id` that belongs to an `owner`,
    /// best first, ties broken by id.
    pub async fn search(
        &self,
        owner: Owner,
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.search(owner, space_id, query, limit).await,
        }
    }

    /// Drops every row of one owner, across spaces.
    pub async fn forget(&self, owner: Owner, id: &str) -> Result<(), StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.forget(owner, id).await,
        }
    }

    pub async fn count(&self, owner: Owner, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.count(owner, space_id).await,
        }
    }

    /// Drops the rows `owner` holds in `space_id`; the space itself stays.
    pub async fn drop_space(&self, owner: Owner, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.drop_space(owner, space_id).await,
        }
    }

    /// One page of rows ordered by owner id, starting after `after`; the
    /// cursor a resumable copy needs.
    pub async fn iter(
        &self,
        owner: Owner,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.iter(owner, space_id, after, limit).await,
        }
    }

    /// Every (owner kind, space) that holds at least one row.
    pub async fn layout(&self) -> Result<Vec<(Owner, SpaceHeader)>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.layout().await,
        }
    }

    /// Changes after every vector mutation and only then.
    pub async fn revision(&self) -> Result<String, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.revision().await,
        }
    }
}

#[must_use]
pub fn encode_f32le(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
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

pub(crate) type Entry = std::sync::Arc<(String, Vec<f32>)>;

#[derive(Clone, Debug)]
pub(crate) enum VectorOp {
    Upsert(Vec<VectorRow>),
    Forget { owner: Owner, id: String },
}

pub(crate) fn touches(ops: &[VectorOp], owner: Owner, space_id: &str) -> bool {
    ops.iter().any(|op| match op {
        VectorOp::Upsert(rows) => rows
            .iter()
            .any(|r| r.owner == owner && r.space_id == space_id),
        VectorOp::Forget { owner: of, .. } => *of == owner,
    })
}

/// A cached (owner kind, space) list with `ops` applied, rows unit length.
pub(crate) fn overlay(
    base: &[Entry],
    ops: &[VectorOp],
    owner: Owner,
    space_id: &str,
) -> Vec<Entry> {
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
                    .filter(|r| r.owner == owner && r.space_id == space_id)
                {
                    let e = std::sync::Arc::new((r.memory_id.clone(), normalized(&r.v)));
                    match at.get(&r.memory_id) {
                        Some(&i) => v[i] = e,
                        None => {
                            at.insert(r.memory_id.clone(), v.len());
                            v.push(e);
                        }
                    }
                }
            }
            VectorOp::Forget { owner: of, id } if *of == owner => {
                v.retain(|e| e.0 != *id);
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
        let score = unit_dot(q, &e.1);
        let keep = heap.len() < limit || heap.peek().is_some_and(|w| outranks(score, &e.0, &w.0));
        if keep {
            if heap.len() == limit {
                heap.pop();
            }
            heap.push(Worst(ScoredRow {
                memory_id: e.0.clone(),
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

fn rank(scored: &mut Vec<ScoredRow>, limit: usize) {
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

    fn space() -> SpaceHeader {
        SpaceHeader {
            id: "m@2".to_owned(),
            model: "m".to_owned(),
            dimensions: 2,
            revision: None,
        }
    }

    fn row(space_id: &str, v: &[f32]) -> VectorRow {
        VectorRow {
            owner: Owner::Node,
            space_id: space_id.to_owned(),
            hash: None,
            memory_id: "n1".to_owned(),
            v: v.to_vec(),
        }
    }

    #[test]
    fn a_vector_the_space_cannot_rank_is_refused_with_its_reason() {
        let refusal = |v: &[f32]| match check_rows(&space(), &[row("m@2", v)]) {
            Err(VectorError::Invalid(msg)) => msg,
            other => panic!("{v:?}: {other:?}"),
        };
        assert!(check_rows(&space(), &[row("m@2", &[0.5, -2.0])]).is_ok());
        assert!(check_rows(&space(), &[]).is_ok());
        assert_eq!(
            refusal(&[1.0]),
            "vector for n1 in the space m@2 has 1 dimensions, not 2"
        );
        assert_eq!(
            refusal(&[1.0, 0.0, 0.0]),
            "vector for n1 in the space m@2 has 3 dimensions, not 2"
        );
        for v in [
            [f32::NAN, 1.0],
            [1.0, f32::INFINITY],
            [f32::NEG_INFINITY, 0.0],
            [f32::MAX, f32::MAX],
        ] {
            assert_eq!(refusal(&v), "vector for n1 in the space m@2 is not finite");
        }
        for v in [[0.0, 0.0], [-0.0, 0.0], [1e-30, 0.0]] {
            assert_eq!(refusal(&v), "vector for n1 in the space m@2 has zero norm");
        }
        match check_rows(&space(), &[row("n@2", &[1.0, 0.0])]) {
            Err(VectorError::Invalid(msg)) => {
                assert_eq!(msg, "vector for n1 names the space n@2, not m@2");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn f32_blobs_round_trip_little_endian() {
        let v = [0.001_181_194_f32, -1.5, 0.0, f32::MAX];
        let buf = encode_f32le(&v);
        assert_eq!(buf.len(), 16);
        assert_eq!(&buf[4..8], &(-1.5_f32).to_le_bytes());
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
                std::sync::Arc::new((format!("m{i:05}"), normalized(&v)))
            })
            .collect()
    }

    fn full_sort(q: &[f32], rows: &[Entry], limit: usize) -> Vec<ScoredRow> {
        let q = normalized(q);
        let mut all: Vec<ScoredRow> = rows
            .iter()
            .map(|e| ScoredRow {
                memory_id: e.0.clone(),
                score: unit_dot(&q, &e.1),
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
