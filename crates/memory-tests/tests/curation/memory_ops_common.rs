#![allow(dead_code)]

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};
use memory_store::filesystem::{FS_STORAGE_FACTORY, FsStorage};
use memory_store::port::{MemoryPatch, StorageFactory as _, StorageLike, StoreError};
use memory_tests::{TempDir, memory_frontmatter_entries, temp_dir};

pub const FIXTURE: &str = include_str!("../../../../fixtures/curation/memory-ops-cases.json");

pub fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|err| panic!("fixture is not JSON: {err}"))
}

pub fn field<'a>(val: &'a JsonValue, key: &str) -> &'a JsonValue {
    val.get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

pub fn array<'a>(val: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(val, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

pub fn text<'a>(val: &'a JsonValue, key: &str) -> &'a str {
    field(val, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

pub fn opt_text<'a>(val: &'a JsonValue, key: &str) -> Option<&'a str> {
    val.get(key).and_then(JsonValue::as_str)
}

pub fn num(val: &JsonValue, key: &str) -> f64 {
    field(val, key)
        .as_f64()
        .unwrap_or_else(|| panic!("{key} is not a number"))
}

pub fn flag(val: &JsonValue, key: &str) -> bool {
    val.get(key).and_then(JsonValue::as_bool).unwrap_or(false)
}

pub fn canonical(val: &JsonValue) -> JsonValue {
    match val {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(canonical).collect()),
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(key, val)| (key.clone(), canonical(val)))
                .collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            JsonValue::Object(sorted)
        }
        other => other.clone(),
    }
}

pub fn to_json<T: serde::Serialize>(val: &T) -> JsonValue {
    let line = serde_json::to_string(val).unwrap_or_else(|err| panic!("{err}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|err| panic!("{err}"))
}

pub fn ok<T>(res: Result<T, StoreError>, what: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{what}: {err}"),
    }
}

pub fn entries_of(val: &JsonValue) -> Vec<(String, JsonValue)> {
    val.as_object()
        .unwrap_or_else(|| panic!("not an object"))
        .to_vec()
}

pub fn write_of(seed: &JsonValue) -> MemoryWrite {
    MemoryWrite {
        frontmatter: MemoryFrontmatter::from_entries(entries_of(field(seed, "frontmatter"))),
        content: text(seed, "content").to_owned(),
    }
}

pub async fn open_store(prefix: &str) -> (TempDir, FsStorage) {
    let dir = temp_dir(prefix);
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    ok(storage.ensure_directories().await, "ensure_directories");
    storage.invalidate_cache();
    (dir, storage)
}

pub async fn seed_all<S: StorageLike>(storage: &S, seeds: &[JsonValue]) {
    for seed in seeds {
        ok(storage.write_memory(write_of(seed)).await, "write_memory");
    }
}

pub fn put_file(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|err| panic!("{err}"));
    }
    std::fs::write(path, body).unwrap_or_else(|err| panic!("{err}"));
}

pub fn file_bytes(dir: &Path, rel: &str) -> JsonValue {
    match std::fs::read_to_string(dir.join(rel)) {
        Ok(body) => JsonValue::String(body),
        Err(_) => JsonValue::Null,
    }
}

fn sorted_lines(body: &str) -> Vec<String> {
    let mut lines: Vec<String> = body.lines().map(str::to_owned).collect();
    if let Some(rows) = lines.get_mut(1..) {
        rows.sort();
    }
    lines
}

pub fn assert_bytes(name: &str, rel: &str, actual: &JsonValue, expected: &JsonValue) {
    if rel.ends_with("vectors.jsonl")
        && let (Some(a), Some(e)) = (actual.as_str(), expected.as_str())
    {
        assert_eq!(sorted_lines(a), sorted_lines(e), "{name}: rows of {rel}");
        return;
    }
    assert_eq!(actual, expected, "{name}: bytes of {rel}");
}

pub fn snapshot_of(files: &[MemoryFile]) -> JsonValue {
    let mut out: Vec<JsonValue> = files
        .iter()
        .map(|file| {
            JsonValue::Object(vec![
                (
                    "id".to_owned(),
                    JsonValue::String(file.frontmatter.id().unwrap_or_default().to_owned()),
                ),
                (
                    "locator".to_owned(),
                    JsonValue::String(file.locator.clone()),
                ),
                (
                    "frontmatter".to_owned(),
                    JsonValue::Object(memory_frontmatter_entries(&file.frontmatter)),
                ),
                (
                    "content".to_owned(),
                    JsonValue::String(file.content.clone()),
                ),
            ])
        })
        .collect();
    out.sort_by(|a, b| text(a, "id").cmp(text(b, "id")));
    JsonValue::Array(out)
}

pub async fn snapshot_namespaces<S: StorageLike>(storage: &S, namespaces: &[&str]) -> JsonValue {
    let mut all: Vec<MemoryFile> = Vec::new();
    for ns in namespaces {
        all.extend(ok(storage.read_all_memories(Some(ns)).await, "read_all"));
    }
    canonical(&snapshot_of(&all))
}

pub type RemoveFault<'a> = Box<dyn Fn(&Path) -> Option<String> + Send + Sync + 'a>;

pub struct FaultyRemove<'a, S: StorageLike> {
    pub inner: &'a S,
    pub fails: RemoveFault<'a>,
}

impl<S: StorageLike> StorageLike for FaultyRemove<'_, S> {
    async fn ensure_directories(&self) -> Result<(), StoreError> {
        self.inner.ensure_directories().await
    }

    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        self.inner.write_memory(write).await
    }

    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.get_memory_by_id(id, namespace).await
    }

    async fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.read_memory_by_locator(locator).await
    }

    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.inner.read_all_memories(namespace).await
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.update_memory(id, patch, clear).await
    }

    async fn record_access(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.inner.record_access(id, at_iso).await
    }

    async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.inner.record_recurrence(id, at_iso).await
    }

    async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
        if let Some(msg) = (self.fails)(locator) {
            return Err(StoreError::message(msg));
        }
        self.inner.remove_memory_file(locator).await
    }

    async fn invalidate_memory(&self, id: &str) -> Result<(), StoreError> {
        self.inner.invalidate_memory(id).await
    }

    fn invalidate_cache(&self) {
        self.inner.invalidate_cache();
    }
}
