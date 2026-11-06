//! `memory-service` — generic engine configuration, pipelines and maintenance.
//!
//! Config, extraction/recall/observe pipelines, LLM and embedding clients,
//! alarms, Telegram delivery, the janitor and maintenance work.

#![forbid(unsafe_code)]
#![recursion_limit = "512"]

/// `Date.prototype.toISOString` for the instant types the janitor clock
/// renders; the same formatter the rest of the port uses.
pub use memory_core::iso_instant;
/// `Date.parse` for the bounded timestamps the janitor ledger and the
/// scheduler write and read.
pub use memory_core::temporal::parse_instant;

pub mod activity;
pub mod admin;
pub mod agent_settings;
pub mod alarm;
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
pub mod entity_alias;
pub mod env_compat;
pub mod extraction;
pub mod fault;
pub mod governance;
pub mod import;
pub mod import_admin;
pub mod import_sources;
pub mod ingest_journal;
pub mod janitor;
pub mod janitor_cron;
pub mod judge;
pub mod llm;
pub mod log_scrub;
pub mod maintain;
pub mod memory_fields;
pub mod memory_summary;
pub mod observe;
pub mod overview;
pub mod persist;

pub mod agent_identity;
pub mod purge;
pub mod random;
pub mod recall_feedback;
pub mod recall_journal;
pub mod request_filters;
pub mod rule_proposals;
pub mod sanitize;
pub mod service;
pub mod settings;
pub mod sha1;
pub mod signal;
pub mod sweep;
pub mod telegram;
pub mod tls;
pub mod token_usage;
pub mod usage;
pub mod vector_store;

pub mod overview_stats;
#[cfg(test)]
pub mod test_support;
