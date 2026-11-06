//! The derived graph: vocabulary, build, validity, traversal and the view
//! store.
//!
//! Nothing here is persisted and nothing here does I/O: a corpus goes in, a
//! view comes out, and a walk over that view is deterministic.

pub mod build;
pub mod store;
pub mod traverse;
pub mod types;
pub mod validity;
