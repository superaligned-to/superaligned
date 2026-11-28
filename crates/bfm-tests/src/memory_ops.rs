use std::path::{Path, PathBuf};

use crate::{TempDir, memory_frontmatter_entries, temp_dir};
use bfm_engine::core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};
use bfm_engine::store::port::{MemoryPatch, StorageLike, StoreError};
use bfm_engine::store::postgres::PostgresStorage;
use serde_json::Value;

pub const FIXTURE: &str = include_str!("../../../fixtures/curation/memory-ops-cases.json");

pub fn fixture() -> Value {
    serde_json::from_str::<Value>(FIXTURE)
        .unwrap_or_else(|err| panic!("fixture is not JSON: {err}"))
}

pub fn field<'a>(val: &'a Value, key: &str) -> &'a Value {
    val.get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

pub fn array<'a>(val: &'a Value, key: &str) -> &'a [Value] {
    field(val, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

pub fn text<'a>(val: &'a Value, key: &str) -> &'a str {
    field(val, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

pub fn opt_text<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

pub fn num_of(val: &Value, key: &str) -> f64 {
    field(val, key)
        .as_f64()
        .unwrap_or_else(|| panic!("{key} is not a number"))
}

pub fn flag(val: &Value, key: &str) -> bool {
    val.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub fn canonical(val: &Value) -> Value {
    match val {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(entries) => {
            let mut sorted: Vec<(String, Value)> = entries
                .iter()
                .filter(|(key, _)| *key != "locator")
                .map(|(key, val)| (key.clone(), canonical(val)))
                .collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(sorted.into_iter().collect())
        }
        Value::Number(n) => bfm_engine::core::json::num(n.as_f64().unwrap_or_default()),
        other => other.clone(),
    }
}

pub fn to_json<T: serde::Serialize>(val: &T) -> Value {
    let line = serde_json::to_string(val).unwrap_or_else(|err| panic!("{err}"));
    serde_json::from_str::<Value>(&line).unwrap_or_else(|err| panic!("{err}"))
}

pub fn ok<T>(res: Result<T, StoreError>, what: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{what}: {err}"),
    }
}

pub fn entries_of(val: &Value) -> Vec<(String, Value)> {
    val.as_object()
        .unwrap_or_else(|| panic!("not an object"))
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn write_of(seed: &Value) -> MemoryWrite {
    MemoryWrite {
        frontmatter: MemoryFrontmatter::from_entries(entries_of(field(seed, "frontmatter"))),
        content: text(seed, "content").to_owned(),
    }
}

pub async fn open_store(prefix: &str) -> (TempDir, PostgresStorage) {
    let dir = temp_dir(prefix);
    let storage = dir.storage();
    ok(storage.ensure_directories().await, "ensure_directories");
    storage.invalidate_cache();
    (dir, storage)
}

pub async fn seed_all<S: StorageLike>(storage: &S, seeds: &[Value]) {
    for seed in seeds {
        ok(storage.write_memory(write_of(seed)).await, "write_memory");
    }
}

pub async fn put_file(dir: &Path, rel: &str, body: &str) {
    bfm_engine::store::registry::write_state_file(&dir.join(rel), body)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
}

pub async fn file_bytes(dir: &Path, rel: &str) -> Value {
    match bfm_engine::store::registry::read_state(&dir.join(rel)).await {
        Ok(Some(body)) => Value::String(body),
        _ => Value::Null,
    }
}

fn sorted_lines(body: &str) -> Vec<String> {
    let mut lines: Vec<String> = body.lines().map(str::to_owned).collect();
    if let Some(rows) = lines.get_mut(1..) {
        rows.sort();
    }
    lines
}

pub fn assert_bytes(name: &str, rel: &str, actual: &Value, expected: &Value) {
    if rel.ends_with("vectors.jsonl")
        && let (Some(a), Some(e)) = (actual.as_str(), expected.as_str())
    {
        assert_eq!(sorted_lines(a), sorted_lines(e), "{name}: rows of {rel}");
        return;
    }
    assert_eq!(actual, expected, "{name}: bytes of {rel}");
}

pub fn snapshot_of(files: &[MemoryFile]) -> Value {
    let mut out: Vec<Value> = files
        .iter()
        .map(|file| {
            Value::Object(
                vec![
                    (
                        "id".to_owned(),
                        Value::String(file.frontmatter.id().unwrap_or_default().to_owned()),
                    ),
                    ("locator".to_owned(), Value::String(file.locator.clone())),
                    (
                        "frontmatter".to_owned(),
                        Value::Object(
                            memory_frontmatter_entries(&file.frontmatter)
                                .into_iter()
                                .collect(),
                        ),
                    ),
                    ("content".to_owned(), Value::String(file.content.clone())),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    out.sort_by(|a, b| text(a, "id").cmp(text(b, "id")));
    Value::Array(out)
}

pub async fn snapshot_namespaces<S: StorageLike>(storage: &S, namespaces: &[&str]) -> Value {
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

    async fn erase_node(&self, id: &str) -> Result<bool, StoreError> {
        self.inner.erase_node(id).await
    }

    async fn node_versions(&self, id: &str) -> Result<Vec<MemoryFile>, StoreError> {
        self.inner.node_versions(id).await
    }

    async fn invalidate_memory(&self, id: &str) -> Result<(), StoreError> {
        self.inner.invalidate_memory(id).await
    }

    fn invalidate_cache(&self) {
        self.inner.invalidate_cache();
    }
}
