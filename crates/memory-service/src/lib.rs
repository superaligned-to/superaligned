//! `memory-service` — generic engine configuration and pipelines.
//!
//! Config, extraction/recall/observe pipelines, LLM and embedding clients,
//! alarms and Telegram delivery.

#![forbid(unsafe_code)]
#![recursion_limit = "512"]

/// `Date.prototype.toISOString`; the formatter the rest of the port uses.
pub use memory_core::iso_instant;
/// `Date.parse` for the bounded timestamps journals and ledgers write and read.
pub use memory_core::temporal::parse_instant;

pub mod activity;
pub mod admin;
pub mod agent;
pub mod agent_settings;
pub mod alarm;
pub mod backup;
pub mod buffer;
pub mod chunk;
pub mod config;
pub mod correction;
pub mod correction_apply;
pub mod correction_ledger;
pub mod costs;
pub mod decide;
pub mod doctor;
pub mod embeddings;
pub mod embeddings_rebuild;
pub mod entity_alias;
pub mod env_compat;
pub mod extraction;
pub mod fault;
pub mod import;
pub mod import_admin;
pub mod import_sources;
pub mod ingest_queue;
pub mod judge;
pub mod llm;
pub mod log_scrub;
pub mod memory_fields;
pub mod memory_summary;
pub mod overview;
pub mod persist;

pub mod agent_identity;
pub mod profile;
pub mod purge;
pub mod random;
pub mod recall_feedback;
pub mod recall_journal;
pub mod request_filters;
pub mod sanitize;
pub mod service;
pub mod settings;
pub mod sha1;
pub mod signal;
pub mod sources;
pub mod sources_backfill;
pub mod sweep;
pub mod telegram;
pub mod tls;
pub mod token_usage;
pub mod usage;
pub mod vector_store;

pub mod overview_stats;
#[cfg(test)]
pub mod test_support;
