//! The Rust half of the bidirectional contract: write a
//! store tree through the Rust backend, then publish a manifest of what the
//! Rust reader saw in it. `apps/server/scripts/check-store-fixture.mjs` reads
//! the same tree through the real Node implementation and must see exactly
//! that — the evidence that a Rust-written tree reads in Node.
//!
//! The manifest schema is deliberately the one the Node generator publishes
//! (`fixtures/store/fs-small.json`), so one comparator shape serves both
//! directions: `records` (sorted by id), `byNamespace` (`all` plus each
//! namespace), `files` (every file, relative path to bytes) and `state`
//! (state-store reads).

use std::path::Path;

use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_store::filesystem::{FS_STORAGE_FACTORY, FilesystemStateStore};
use memory_store::port::{MemoryPatch, StateStore, StorageFactory, StorageLike};

/// The namespaces the scenario spans; `byNamespace` records each plus `all`.
const NAMESPACES: [&str; 2] = ["default", "project-alice"];

/// The scenario's error surface: storage refusals and I/O.
pub type FixtureError = Box<dyn std::error::Error + Send + Sync>;

fn frontmatter(id: &str, category: MemoryCategory, namespace: &str) -> MemoryFrontmatter {
    MemoryFrontmatter::new(
        id,
        category,
        "2026-04-01T00:00:00.000Z",
        "2026-04-01T00:00:00.000Z",
        "rust-fixture",
        namespace,
    )
}

fn with(
    mut frontmatter: MemoryFrontmatter,
    key: &str,
    value: impl Into<JsonValue>,
) -> MemoryFrontmatter {
    frontmatter.set(key, value);
    frontmatter
}

/// Writes the Rust-authored tree: every mutation the file format carries
/// (write, patch with clear, recurrence, access, delete) plus the state store.
pub async fn write_tree(dir: &Path) -> Result<(), FixtureError> {
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let storage = FS_STORAGE_FACTORY.create(dir);
    storage.ensure_directories().await?;
    storage.invalidate_cache();

    storage
        .write_memory(MemoryWrite {
            frontmatter: frontmatter("rust-mem-1", MemoryCategory::Fact, "default"),
            content: "the Rust writer put this here".to_owned(),
        })
        .await?;

    let decision = with(
        with(
            frontmatter("rust-mem-2", MemoryCategory::Decision, "default"),
            "tags",
            JsonValue::Array(vec!["rust".into(), "fixture".into()]),
        ),
        "structuredAttributes",
        JsonValue::Object(vec![
            ("city".to_owned(), JsonValue::from("NYC")),
            ("country".to_owned(), JsonValue::from("US")),
        ]),
    );
    storage
        .write_memory(MemoryWrite {
            frontmatter: decision,
            content: "a decision with structured attributes".to_owned(),
        })
        .await?;

    // A patch with a clear: the field must be gone in the Node read, not empty.
    let superseded = with(
        frontmatter("rust-mem-3", MemoryCategory::Fact, "default"),
        "supersededBy",
        "rust-mem-2",
    );
    storage
        .write_memory(MemoryWrite {
            frontmatter: superseded,
            content: "a record that will be patched".to_owned(),
        })
        .await?;
    let mut patch = MemoryPatch::new();
    patch.set("status", "superseded");
    patch.set("supersededAt", "2026-04-02T00:00:00.000Z");
    storage
        .update_memory("rust-mem-3", &patch, &["supersededBy"])
        .await?;

    storage
        .write_memory(MemoryWrite {
            frontmatter: frontmatter("rust-mem-4", MemoryCategory::Preference, "default"),
            content: "counted twice and read once".to_owned(),
        })
        .await?;
    storage
        .record_recurrence("rust-mem-4", "2026-04-03T00:00:00.000Z")
        .await?;
    storage
        .record_recurrence("rust-mem-4", "2026-04-04T00:00:00.000Z")
        .await?;
    storage
        .record_access("rust-mem-4", "2026-04-05T00:00:00.000Z")
        .await?;

    storage
        .write_memory(MemoryWrite {
            frontmatter: with(
                frontmatter("rust-mem-5", MemoryCategory::Moment, "default"),
                "source",
                "he said \"hi\" \\ 日本語 — ✓",
            ),
            content: "unicode body:\nline\u{2028}sep\n\n\nend ✓ 日本語".to_owned(),
        })
        .await?;

    storage
        .write_memory(MemoryWrite {
            frontmatter: frontmatter("rust-mem-6", MemoryCategory::Fact, "project-alice"),
            content: "an Alice project note, written by Rust".to_owned(),
        })
        .await?;

    // A record that is deleted again: the manifest must not list it, and the
    // Node read must not see it either.
    let gone_target = storage
        .write_memory(MemoryWrite {
            frontmatter: frontmatter("rust-mem-gone", MemoryCategory::Fact, "default"),
            content: "deleted before the manifest was taken".to_owned(),
        })
        .await?;
    let locator = memory_store::locator::path_to_locator(dir, &gone_target);
    storage.remove_memory_file(Path::new(&locator)).await?;

    let state = FilesystemStateStore::new(dir);
    state
        .write(
            "state/settings.json",
            "{\"defaultNamespace\":\"default\",\"namespaces\":[\"project-alice\"]}\n",
        )
        .await?;
    state
        .append(
            "state/events.jsonl",
            "{\"stage\":\"buffer\",\"verdict\":\"queued\"}\n",
        )
        .await?;
    state
        .append(
            "state/events.jsonl",
            "{\"stage\":\"persist\",\"verdict\":\"written\"}\n",
        )
        .await?;
    Ok(())
}

fn json_text(value: &str) -> JsonValue {
    JsonValue::from(value)
}

fn frontmatter_to_json(frontmatter: &MemoryFrontmatter) -> JsonValue {
    let mut object = JsonValue::Object(Vec::new());
    for (key, value) in frontmatter.entries() {
        object.object_insert(key, value.clone());
    }
    object
}

/// Records every file under `dir` as relative forward-slashed paths.
fn walk_files(dir: &Path, prefix: &str, acc: &mut Vec<String>) -> Result<(), FixtureError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            walk_files(&entry.path(), &relative, acc)?;
        } else if file_type.is_file() {
            acc.push(relative);
        }
    }
    Ok(())
}

/// Reads the tree through the Rust store and builds the manifest its writer
/// publishes. One fresh instance, caches cleared first, so the manifest is
/// what a new process would see.
pub async fn read_manifest(dir: &Path) -> Result<JsonValue, FixtureError> {
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let storage = FS_STORAGE_FACTORY.create(dir);

    let mut records = Vec::new();
    for memory in storage.read_all_memories(None).await? {
        let id = memory.frontmatter.id().unwrap_or_default().to_owned();
        let namespace = memory
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut record = JsonValue::Object(Vec::new());
        record.object_insert("id", json_text(&id));
        record.object_insert("locator", json_text(&memory.locator));
        record.object_insert("namespace", json_text(&namespace));
        record.object_insert("frontmatter", frontmatter_to_json(&memory.frontmatter));
        record.object_insert("content", json_text(&memory.content));
        record.object_insert("hash", json_text(&compute_hash(&memory.content)));
        records.push(record);
    }
    records.sort_by(|left, right| {
        let left = left
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let right = right
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        left.cmp(right)
    });

    let mut by_namespace = JsonValue::Object(Vec::new());
    let all_ids: Vec<JsonValue> = records
        .iter()
        .filter_map(|record| record.get("id").cloned())
        .collect();
    by_namespace.object_insert("all", JsonValue::Array(all_ids));
    for namespace in NAMESPACES {
        let ids: Vec<JsonValue> = storage
            .read_all_memories(Some(namespace))
            .await?
            .into_iter()
            .map(|memory| json_text(memory.frontmatter.id().unwrap_or_default()))
            .collect();
        by_namespace.object_insert(namespace, JsonValue::Array(ids));
    }

    let mut file_paths = Vec::new();
    walk_files(dir, "", &mut file_paths)?;
    file_paths.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let mut files = JsonValue::Object(Vec::new());
    for relative in &file_paths {
        let absolute = dir.join(relative);
        let body = std::fs::read_to_string(&absolute)?;
        files.object_insert(relative.as_str(), json_text(&body));
    }

    let state = FilesystemStateStore::new(dir);
    let mut state_reads = JsonValue::Object(Vec::new());
    for key in ["state/settings.json", "state/events.jsonl"] {
        if let Some(body) = state.read(key).await? {
            state_reads.object_insert(key, json_text(&body));
        }
    }

    let mut manifest = JsonValue::Object(Vec::new());
    manifest.object_insert(
        "generatedBy",
        json_text("crates/memory-bench/src/store_fixture.rs"),
    );
    manifest.object_insert("records", JsonValue::Array(records));
    manifest.object_insert("byNamespace", by_namespace);
    manifest.object_insert("files", files);
    manifest.object_insert("state", state_reads);
    Ok(manifest)
}

/// Writes the tree and its manifest; the bin and the bidirectional lane share
/// this so there is one definition of the Rust-authored fixture.
pub async fn write_tree_with_manifest(
    dir: &Path,
    manifest_path: &Path,
) -> Result<(usize, usize), FixtureError> {
    write_tree(dir).await?;
    let manifest = read_manifest(dir).await?;
    let records = manifest
        .get("records")
        .and_then(JsonValue::as_array)
        .map_or(0, <[JsonValue]>::len);
    let files = manifest
        .get("files")
        .and_then(JsonValue::as_object)
        .map_or(0, <[(String, JsonValue)]>::len);
    std::fs::create_dir_all(manifest_path.parent().unwrap_or_else(|| Path::new(".")))?;
    std::fs::write(manifest_path, manifest.to_json_string())?;
    Ok((records, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_written_tree_publishes_a_manifest_with_the_deleted_record_absent() {
        let dir = crate::tests_support::temp_dir("memory-rust-fixture-");
        write_tree(dir.path())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let manifest = read_manifest(dir.path())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let records = manifest
            .get("records")
            .and_then(JsonValue::as_array)
            .unwrap_or_default();
        let ids: Vec<&str> = records
            .iter()
            .filter_map(|record| record.get("id").and_then(JsonValue::as_str))
            .collect();
        assert_eq!(
            ids,
            [
                "rust-mem-1",
                "rust-mem-2",
                "rust-mem-3",
                "rust-mem-4",
                "rust-mem-5",
                "rust-mem-6",
            ],
            "a deleted record must not appear and the order must be by id"
        );
        let cleared = records
            .iter()
            .find(|record| record.get("id").and_then(JsonValue::as_str) == Some("rust-mem-3"))
            .and_then(|record| record.get("frontmatter"))
            .unwrap_or_else(|| panic!("rust-mem-3 must be in the manifest"));
        assert!(
            cleared.get("supersededBy").is_none(),
            "the cleared field must be absent, not empty"
        );
        let recurrence = records
            .iter()
            .find(|record| record.get("id").and_then(JsonValue::as_str) == Some("rust-mem-4"))
            .and_then(|record| record.get("frontmatter"))
            .and_then(|frontmatter| frontmatter.get("recurrence"))
            .unwrap_or_else(|| panic!("rust-mem-4 must carry its recurrence"));
        assert_eq!(
            recurrence.get("count").and_then(JsonValue::as_f64),
            Some(2.0)
        );
    }
}
