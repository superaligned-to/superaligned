//! `bfm-tests` — shared helpers for the cross-crate lanes (unpublished).
//!
//! Integration tests live here as `tests/<lane>/`: Rust-owned storage,
//! lifecycle, parity, wire/MCP/CLI, and harness behavior. Unit tests stay
//! colocated in `crates/*/src`.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]
pub mod conformance;
pub mod http_bridge;
pub mod recall_bench;
pub mod stored_graph;

use std::path::{Path, PathBuf};

pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The repository root: `crates/bfm-tests` is two levels down.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

pub use bfm_engine::store::testing::{TempDir, temp_dir};

#[must_use]
pub fn vocab() -> bfm_engine::core::vocab::Vocabulary {
    bfm_engine::service::profile::compile(bfm_engine::service::profile::default_profile())
        .unwrap_or_else(|e| panic!("{e}"))
}
