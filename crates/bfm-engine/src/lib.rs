//! `bfm-engine` — embeddable BFM memory and knowledge-graph engine.
//!
//! Layers, in dependency order:
//! - `beam`, `ctxpack` — pure domain helpers.
//! - `core` — domain types, graph math, recall/search math, namespaces, temporal helpers.
//! - `store` — storage ports, atomic writes, PostgreSQL and pgvector backends.
//! - `service` — engine configuration, pipelines, embeddings, and TLS setup.
//! - `memory` — memory-profile recall layered over engine ranking.
//! - `llm` (`feature = "llm"`) — minimal LLM transport client (OpenAI-compatible and harness CLIs).
//! - `server` (`feature = "server"`) — HTTP and MCP server surface and boot helpers.
//! - `pg` (`feature = "postgres-embedded"`) — managed embedded PostgreSQL cluster lifecycle.

#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod beam;
pub mod core;
pub mod ctxpack;
#[cfg(feature = "llm")]
pub mod llm;
pub mod memory;
#[cfg(feature = "postgres-embedded")]
pub mod pg;
#[cfg(feature = "server")]
pub mod server;
pub mod service;
pub mod store;

pub use core::iso_instant;
pub use core::temporal::parse_instant;
#[cfg(feature = "server")]
pub use server::boot;
pub use service::{config, embeddings, tls};
