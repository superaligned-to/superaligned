//! The vector port: embeddings kept in the graph's schema, one row per
//! (space, node). A space records its model, dimensionality and distance when it is created and
//! never changes afterwards.

use std::fmt;

use crate::store::port::StoreError;
use crate::store::postgres_vectors::PgVectors;

/// The distance every space ranks by.
pub const DISTANCE: &str = "cosine";

/// An embedding space as stored: the engine names its own
/// `model@dimensions[+revision]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceHeader {
    pub id: String,
    pub model: String,
    pub dimensions: u32,
    pub revision: Option<String>,
}

/// One node's vector in one space. `hash` is the hash of the text the
/// vector was made from, and `None` when the caller supplied the vector.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorRow {
    pub space_id: String,
    pub hash: Option<String>,
    pub memory_id: String,
    pub v: Vec<f32>,
}

/// What the vectors hold: rows in the configured space, and the other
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

#[derive(Clone)]
pub enum AnyVectorStore {
    Postgres(PgVectors),
}

impl AnyVectorStore {
    pub async fn space_status(&self, space_id: &str) -> Result<SpaceStatus, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.space_status(space_id).await,
        }
    }

    /// The space as it was created, or `None` when no write has named it.
    pub async fn space(&self, space_id: &str) -> Result<Option<SpaceHeader>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.space(space_id).await,
        }
    }

    /// Writes each row as its node's vector in `space`, replacing the one the
    /// node holds there. The first write to name a space creates it.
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

    /// The rows the named nodes hold in `space_id`.
    pub async fn lookup(
        &self,
        space_id: &str,
        ids: &[String],
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.lookup(space_id, ids).await,
        }
    }

    /// Exact cosine over every row of `space_id`,
    /// best first, ties broken by id.
    pub async fn search(
        &self,
        space_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.search(space_id, query, limit).await,
        }
    }

    /// Drops every row of one node, across spaces.
    pub async fn forget(&self, id: &str) -> Result<(), StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.forget(id).await,
        }
    }

    pub async fn count(&self, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.count(space_id).await,
        }
    }

    /// Drops the rows of `space_id`; the space itself stays.
    pub async fn drop_space(&self, space_id: &str) -> Result<u64, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.drop_space(space_id).await,
        }
    }

    /// One page of rows ordered by node id, starting after `after`; the
    /// cursor a resumable copy needs.
    pub async fn iter(
        &self,
        space_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VectorRow>, StoreError> {
        match self {
            AnyVectorStore::Postgres(s) => s.iter(space_id, after, limit).await,
        }
    }

    /// Every space that holds at least one row.
    pub async fn layout(&self) -> Result<Vec<SpaceHeader>, StoreError> {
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
}
