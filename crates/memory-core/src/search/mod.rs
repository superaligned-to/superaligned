//! The search seam: BM25, the collapse pass, and the in-process backend.
//!
//! `search/{bm25,collapse,local,port}` mirror `apps/server/src/search/*` plus
//! `search-collapse.ts`. The vector arm of the Node backend (sidecar reads and
//! an embeddings client) is I/O and stays with the service layer; everything
//! here is pure and synchronous over an injected corpus.

pub mod bm25;
pub mod collapse;
pub mod local;
pub mod pagination;
pub mod port;
