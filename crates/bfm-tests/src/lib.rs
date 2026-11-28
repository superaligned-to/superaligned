//! `bfm-tests` — shared helpers for the cross-crate lanes (unpublished).
//!
//! Integration tests live here as `tests/<lane>/`: Rust-owned storage,
//! lifecycle, parity, wire/MCP/CLI, and harness behavior. Unit tests stay
//! colocated in `crates/*/src`.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]
pub mod conformance;
pub mod http_bridge;
pub mod memory_ops;
pub mod recall_bench;
pub mod stored_graph;

use std::path::{Path, PathBuf};

use bfm_engine::core::types::MemoryFrontmatter;
use serde_json::Value;

pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The repository root: `crates/bfm-tests` is two levels down.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

pub use bfm_engine::store::testing::{TempDir, bound_dir, temp_dir};

#[must_use]
pub fn vocab() -> bfm_engine::core::vocab::Vocabulary {
    bfm_engine::service::profile::compile(bfm_engine::service::profile::default_profile())
        .unwrap_or_else(|e| panic!("{e}"))
}

#[must_use]
pub fn json_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{key} is missing or not a string in {value}"))
}

#[must_use]
pub fn memory_frontmatter_entries(frontmatter: &MemoryFrontmatter) -> Vec<(String, Value)> {
    frontmatter
        .entries()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect()
}
