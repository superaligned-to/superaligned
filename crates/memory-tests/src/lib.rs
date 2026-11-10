//! `memory-tests` — shared helpers for the cross-crate lanes (unpublished).
//!
//! Integration tests live here as `tests/<lane>/`: Rust-owned storage,
//! lifecycle, parity, wire/MCP/CLI, and harness behavior. Unit tests stay
//! colocated in `crates/*/src`.

#![forbid(unsafe_code)]
pub mod conformance;
pub mod http_bridge;
pub mod lifecycle;
pub mod recall_bench;
pub mod stored_graph;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFrontmatter;
use memory_store::filesystem::{FilesystemStateStore, FsStorage};
use memory_store::port::{StateStore, StorageLike};

pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The repository root: `crates/memory-tests` is two levels down.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Internal Rust projections absent from the frozen Node golden fixtures.
/// Match files only: `stats` can also be a namespace containing user data.
#[must_use]
pub fn is_rust_projection_file(path: &str) -> bool {
    fn encoded_namespace(name: &str) -> bool {
        let mut rest = name.as_bytes();
        if rest.is_empty() {
            return false;
        }
        while let Some((&head, tail)) = rest.split_first() {
            if head == b'~' {
                if tail.len() < 4
                    || !tail[..4]
                        .iter()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
                {
                    return false;
                }
                rest = &tail[4..];
            } else if head.is_ascii_alphanumeric() || matches!(head, b'_' | b'-') {
                rest = tail;
            } else {
                return false;
            }
        }
        true
    }

    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["stats", "feedback.json"] => true,
        ["stats", namespace, "memories.json" | "ingest.json"] => encoded_namespace(namespace),
        ["stats", namespace, "ingest-hours", file] => {
            encoded_namespace(namespace)
                && file
                    .strip_suffix(".json")
                    .and_then(|hour| hour.parse::<i64>().ok())
                    .is_some_and(|hour| format!("{hour}.json") == *file)
        }
        _ => false,
    }
}

/// A temp directory removed on drop. Hand-rolled rather than taking a
/// `tempfile` dependency: the lockfile ceiling is a written budget.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A process-local counter makes two temp dirs created in the same clock tick
/// distinct; the pid keeps concurrent test binaries apart.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[must_use]
pub fn temp_dir(prefix: &str) -> TempDir {
    let unique = format!(
        "{prefix}{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos()),
        TEMP_COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let path = std::env::temp_dir().join(unique);
    match std::fs::create_dir_all(&path) {
        Ok(()) => TempDir { path },
        Err(error) => panic!("could not create {}: {error}", path.display()),
    }
}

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

/// Every file under `dir`, relative forward-slashed and sorted.
#[must_use]
pub fn walk_files(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, acc: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                walk(&entry.path(), &relative, acc);
            } else if file_type.is_file() {
                acc.push(relative);
            }
        }
    }
    let mut acc = Vec::new();
    walk(dir, "", &mut acc);
    acc.sort();
    acc
}

fn frontmatter_map(
    entries: impl Iterator<Item = (String, JsonValue)>,
) -> BTreeMap<String, JsonValue> {
    entries.collect()
}

/// Reads a store tree through the Rust backend and asserts every read the
/// manifest records: files, records (by id, by locator, namespace-scoped), the
/// per-namespace listings, content hashes and the state-store reads recorded
/// in the fixture manifest.
pub async fn assert_tree_matches(tree: &Path, manifest: &JsonValue) {
    let storage = FsStorage::new(tree);

    // The manifest's files must be exactly what is on disk, byte for byte.
    let on_disk = walk_files(tree);
    let files = manifest
        .get("files")
        .and_then(JsonValue::as_object)
        .unwrap_or_else(|| panic!("the manifest has no files object"));
    let mut expected_files: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    expected_files.sort_unstable();
    assert_eq!(
        on_disk, expected_files,
        "the file set differs from the manifest"
    );
    for (relative, body) in files {
        let bytes = std::fs::read_to_string(tree.join(relative))
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        assert_eq!(
            &bytes,
            body.as_str().unwrap_or_default(),
            "bytes of {relative}"
        );
    }

    // Records: every read path must answer what the writer recorded.
    let records = json_array(manifest, "records");
    assert!(!records.is_empty(), "the manifest has no records");
    let all = storage
        .read_all_memories(None)
        .await
        .unwrap_or_else(|error| panic!("unscoped read failed: {error}"));
    let mut all_ids: Vec<&str> = all
        .iter()
        .map(|memory| memory.frontmatter.id().unwrap_or_default())
        .collect();
    let mut expected_ids: Vec<&str> = records
        .iter()
        .map(|record| json_str(record, "id"))
        .collect();
    all_ids.sort_unstable();
    expected_ids.sort_unstable();
    assert_eq!(
        all_ids, expected_ids,
        "the unscoped read must see exactly the recorded ids"
    );

    for record in records {
        let id = json_str(record, "id");
        let namespace = json_str(record, "namespace");
        let locator = json_str(record, "locator");
        let content = json_str(record, "content");
        let hash = json_str(record, "hash");

        let by_id = storage
            .get_memory_by_id(id, None)
            .await
            .unwrap_or_else(|error| panic!("get by id {id} failed: {error}"));
        let by_id = by_id.unwrap_or_else(|| panic!("{id}: get_memory_by_id found nothing"));
        assert_eq!(by_id.locator, locator, "{id}: locator");
        assert_eq!(by_id.content, content, "{id}: content");
        assert_eq!(compute_hash(&by_id.content), hash, "{id}: content hash");
        assert_eq!(
            frontmatter_map(
                by_id
                    .frontmatter
                    .entries()
                    .map(|(key, value)| (key.to_owned(), value.clone()))
            ),
            frontmatter_map(
                record
                    .get("frontmatter")
                    .and_then(JsonValue::as_object)
                    .unwrap_or(&[])
                    .iter()
                    .cloned()
            ),
            "{id}: frontmatter differs from the manifest"
        );

        let by_locator = storage
            .read_memory_by_locator(Path::new(locator))
            .await
            .unwrap_or_else(|error| panic!("read by locator {locator} failed: {error}"));
        let by_locator = by_locator.unwrap_or_else(|| panic!("{locator}: found nothing"));
        assert_eq!(
            by_locator.frontmatter, by_id.frontmatter,
            "{id}: the two reads disagree"
        );
        assert_eq!(
            by_locator.content, by_id.content,
            "{id}: the two reads disagree"
        );

        let scoped = storage
            .get_memory_by_id(id, Some(namespace))
            .await
            .unwrap_or_else(|error| panic!("scoped read of {id} failed: {error}"));
        assert!(
            scoped.is_some(),
            "{id}: the namespace-scoped read found nothing"
        );
    }

    // The per-namespace listings, including the unscoped one.
    let by_namespace = manifest
        .get("byNamespace")
        .and_then(JsonValue::as_object)
        .unwrap_or_else(|| panic!("the manifest has no byNamespace object"));
    for (namespace, expected) in by_namespace {
        let expected: Vec<&str> = expected
            .as_array()
            .unwrap_or_else(|| panic!("byNamespace.{namespace} is not an array"))
            .iter()
            .map(|id| id.as_str().unwrap_or_default())
            .collect();
        let scope = if namespace == "all" {
            None
        } else {
            Some(namespace.as_str())
        };
        let listed = storage
            .read_all_memories(scope)
            .await
            .unwrap_or_else(|error| panic!("listing {namespace} failed: {error}"));
        let mut ids: Vec<&str> = listed
            .iter()
            .map(|memory| memory.frontmatter.id().unwrap_or_default())
            .collect();
        let mut expected = expected;
        ids.sort_unstable();
        expected.sort_unstable();
        assert_eq!(ids, expected, "listing for {namespace}");
    }

    // The state-store reads.
    let state = FilesystemStateStore::new(tree);
    let state_manifest = manifest
        .get("state")
        .and_then(JsonValue::as_object)
        .unwrap_or_else(|| panic!("the manifest has no state object"));
    for (key, expected) in state_manifest {
        let read = state
            .read(key)
            .await
            .unwrap_or_else(|error| panic!("state read {key} failed: {error}"));
        assert_eq!(
            read.as_deref(),
            expected.as_str(),
            "state read {key} differs from the manifest"
        );
    }
}

#[must_use]
pub fn memory_frontmatter_entries(frontmatter: &MemoryFrontmatter) -> Vec<(String, JsonValue)> {
    frontmatter
        .entries()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect()
}

#[cfg(test)]
mod projection_tests {
    use super::is_rust_projection_file;

    #[test]
    fn projection_filter_preserves_user_data_in_stats_namespace() {
        for path in [
            "stats/feedback.json",
            "stats/bad~003anamespace/memories.json",
            "stats/main/ingest.json",
            "stats/main/ingest-hours/-1.json",
            "stats/main/ingest-hours/497000.json",
        ] {
            assert!(is_rust_projection_file(path), "{path}");
        }
        for path in [
            "stats",
            "stats/memories/2026-03-01/mem-user.md",
            "stats/aliases.jsonl",
            "stats/main/notes.json",
            "stats/main/ingest-hours/latest.json",
            "stats/main/ingest-hours/+1.json",
            "stats/main/ingest-hours/01.json",
            "stats/bad:alice/memories.json",
            "stats/~bad/memories.json",
        ] {
            assert!(!is_rust_projection_file(path), "{path}");
        }
    }
}
