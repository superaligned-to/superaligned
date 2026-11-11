//! `memory-tests` — shared helpers for the cross-crate lanes (unpublished).
//!
//! Integration tests live here as `tests/<lane>/`: Rust-owned storage,
//! lifecycle, parity, wire/MCP/CLI, and harness behavior. Unit tests stay
//! colocated in `crates/*/src`.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]
pub mod conformance;
pub mod http_bridge;
pub mod lifecycle;
pub mod recall_bench;
pub mod stored_graph;

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFrontmatter;

pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The repository root: `crates/memory-tests` is two levels down.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

pub use memory_store::testing::{TempDir, bound_dir, temp_dir};

/// Reads a JSON manifest through the core JSON value (the same parser both
/// engines' writers feed).
#[must_use]
pub fn read_manifest(path: &Path) -> JsonValue {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    JsonValue::from_json_str(&raw)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()))
}

#[must_use]
pub fn json_str<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("{key} is missing or not a string in {value}"))
}

#[must_use]
pub fn json_array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    value
        .get(key)
        .and_then(JsonValue::as_array)
        .unwrap_or_else(|| panic!("{key} is missing or not an array"))
}

#[must_use]
pub fn memory_frontmatter_entries(frontmatter: &MemoryFrontmatter) -> Vec<(String, JsonValue)> {
    frontmatter
        .entries()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect()
}
