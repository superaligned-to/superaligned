//! `bfm-service`: the engine's use cases over `bfm-store` and `bfm-core`.
//!
//! - Write and curate: `service`, `persist`, `correction`, `purge`, `entity_alias`, `sources`.
//! - Recall and read: `service`, `recall`, `activity`, `memory_fields`.
//! - Ingest log: `ingest_log`.
//! - Embeddings: `embeddings`.
//! - Operate: `config`, `settings`, `profile`, `admin`, `audit`, `backup`, `doctor`.
//! - Shared plumbing: `fault`, `http`, `tls`, `random`, `sha1`, `sanitize`, `request_filters`,
//!   `agent_identity`.

#![forbid(unsafe_code)]
#![warn(unreachable_pub)]
#![recursion_limit = "512"]

/// `Date.prototype.toISOString`; the formatter the rest of the port uses.
pub use bfm_core::iso_instant;
/// `Date.parse` for the bounded timestamps logs and ledgers write and read.
pub(crate) use bfm_core::temporal::parse_instant;

pub mod activity;
pub mod admin;
pub mod audit;
pub mod backup;
pub mod config;
pub mod correction;
pub mod doctor;
pub mod embeddings;
pub mod entity_alias;
pub mod fault;
pub mod http;
pub mod ingest_log;
pub mod memory_fields;
pub mod persist;

pub mod agent_identity;
pub mod profile;
mod provenance;
pub mod purge;
pub mod random;
pub mod recall;
pub mod request_filters;
pub mod sanitize;
pub mod service;
pub mod settings;
pub mod sha1;
pub mod sources;
mod stream_sweep;
pub mod tls;

#[cfg(test)]
pub(crate) mod test_support;
