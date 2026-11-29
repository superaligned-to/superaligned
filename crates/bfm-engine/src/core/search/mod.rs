//! The search seam: BM25 and the in-process backend.
//!
//! The vector arm (sidecar reads and an embeddings client) is I/O and stays
//! with the service layer; everything here is pure and synchronous over an
//! injected corpus.

pub mod bm25;
pub mod community;
pub mod hybrid;
pub mod local;
pub mod nodes;
pub mod port;
