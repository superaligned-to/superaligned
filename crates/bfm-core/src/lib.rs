//! `bfm-core` — the pure domain layer.
//!
//! Types, frontmatter, content hashing, chunking, recall assembly,
//! BM25/local search, graph operations, and quality math.
//! Namespace identifiers and their encodings are data utilities; configured
//! namespace selection stays in the service layer. Authorization context is
//! represented by `access::AccessContext`.

#![forbid(unsafe_code)]

pub mod access;
pub mod base64url;
pub mod category_vocab;
pub mod compat;
pub mod content_hash;
pub mod correction;
pub mod digest;
pub mod entity_alias;
pub mod entity_recall;
pub mod entity_type;
pub mod frontmatter;
pub mod graph;
pub mod importance;
pub mod js_json;
pub mod js_text;
pub mod log;
pub mod log_scrub;
pub mod metrics;
pub mod namespaces;
pub mod pagination;
pub mod pattern;
pub mod recall;
pub mod recall_bind;
pub mod recall_budget;
pub mod recall_sections;
pub mod relative_date;
pub mod search;
pub mod source;
pub mod source_turn;
pub mod supersession;
pub mod temporal;
pub mod toml_json;
pub mod types;
pub mod write_envelope;

pub use base64url::{base64_url_decode, base64_url_encode};
pub use temporal::iso_instant;

pub mod stats;
