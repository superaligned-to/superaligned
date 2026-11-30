//! `bfm-service`: the engine's use cases over `bfm-store` and `bfm-core`.
//!
//! - Write and curate: `service`, `entity_alias`, `sources`, `ontology`.
//! - Recall and read: `service`.
//! - Embeddings: `embeddings`.
//! - Operate: `config`, `admin`.
//! - Utilities: `fault`, `http`, `tls`, `sha1`,
//!   `agent_identity`.

pub use crate::core::iso_instant;
pub mod admin;
pub mod config;
pub mod embeddings;
pub mod entity_alias;
pub mod fault;
pub mod http;

pub mod agent_identity;
pub mod ontology;
mod provenance;
#[allow(clippy::module_inception)]
pub mod service;
pub mod sha1;
pub mod tls;

#[cfg(test)]
pub(crate) mod test_support;
