//! `memory-bench` — the measurement driver (unpublished).
//!
//! Deterministic seeded workload generation, the replay/diff runner that
//! normalizes per the written rules, and the report generator. Never targets a
//! live store: the runner refuses a store path that matches the configured
//! live one.
//!
//! `store_fixture` is the Rust half of the bidirectional contract (a tree and
//! the manifest its writer published). `journal` holds the request-journal
//! format and `diff` the normalized comparator.

#![forbid(unsafe_code)]

pub mod diff;
pub mod extraction_bench;
pub mod graph_bench;
pub mod journal;
pub mod recall_bench;
pub mod replay;
pub mod report;
pub mod rerank_replay;
pub mod store_fixture;
pub mod workload;

/// Parses JSON text (a journal, a comparison-results document) through the
/// same ECMAScript-shaped value every other fixture reader uses, with the
/// parse error named for the caller's report line.
pub fn json_value(text: &str) -> Result<memory_core::js_json::JsonValue, String> {
    memory_core::js_json::JsonValue::from_json_str(text)
        .map_err(|error| format!("not valid JSON: {error}"))
}

/// Shared helpers for the crate's unit tests; hand-rolled to stay inside the
/// dependency ceiling (no `tempfile`).
#[cfg(test)]
pub(crate) mod tests_support {
    use std::path::{Path, PathBuf};

    pub(crate) struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    pub(crate) fn temp_dir(prefix: &str) -> TempDir {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = format!(
            "{prefix}{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos()),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(unique);
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir { path },
            Err(error) => panic!("could not create {}: {error}", path.display()),
        }
    }
}
