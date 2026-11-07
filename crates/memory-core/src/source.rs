//! The read port every pure module consumes: what a corpus source is asked for.
//!
//! `memory-core` performs no I/O and no async. The Node modules this crate
//! ports reach storage through `StorageLike`; the Rust equivalent declares the
//! read half here and the storage crate implements it (U4). Keeping the read
//! side of the seam in `core` is what lets the ranking, graph and recall math be
//! tested against an in-memory corpus with no filesystem, and it is the same
//! seam `storage-port.ts` created on the Node side.
//!
//! Async is a Node artifact of `fs`: the operations are synchronous in
//! substance, so the port is synchronous here and the service layer owns the
//! scheduling (a blocking read behind `spawn_blocking` where the store is
//! filesystem-backed).

use crate::types::{MemoryFile, MemoryWrite};

/// The corpus reads ported modules need. A source is a snapshot: every module
/// treats two calls with the same arguments as the same answer.
pub trait MemorySource {
    /// One record by its id, or `None`.
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile>;

    /// Every record in a namespace, in the backend's own stable order.
    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile>;

    /// The same records as `read_all_memories`, borrowed when the source holds them.
    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
        std::borrow::Cow::Owned(self.read_all_memories(namespace))
    }

    /// Every write in a namespace as `MemoryWrite`s, for the modules that
    /// rebuild an index from the corpus without needing locators.
    fn read_all_writes(&self, namespace: &str) -> Vec<MemoryWrite> {
        self.read_all_memories(namespace)
            .into_iter()
            .map(|file| MemoryWrite {
                frontmatter: file.frontmatter,
                content: file.content,
            })
            .collect()
    }
}

/// An in-memory source: the test and fixture implementation of the port. It is
/// deliberately simple (a hash map per namespace plus an id index) because it
/// exists to feed the pure modules, not to be a store.
#[derive(Clone, Debug, Default)]
pub struct MapSource {
    by_namespace: std::collections::BTreeMap<String, Vec<MemoryFile>>,
    ids: std::collections::HashMap<String, (String, usize)>,
}

impl MapSource {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a record to its namespace, in insertion order, as a directory read
    /// would return it.
    pub fn push(&mut self, file: MemoryFile) {
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(crate::js_json::JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        if let Some(id) = file.frontmatter.id() {
            let idx = self.by_namespace.get(&namespace).map_or(0, Vec::len);
            match self.ids.get(id) {
                Some((held, _)) if *held <= namespace => {}
                _ => {
                    self.ids.insert(id.to_owned(), (namespace.clone(), idx));
                }
            }
        }
        self.by_namespace.entry(namespace).or_default().push(file);
    }

    #[must_use]
    pub fn into_files(self) -> Vec<MemoryFile> {
        self.by_namespace.into_values().flatten().collect()
    }

    /// Replaces a record in place by id, the mutation `updateMemory` performs.
    /// Drops the records `ids` name and adds `fresh`, for a source whose
    /// namespaces hold records in id order, as database stores read them.
    pub fn patch(&mut self, ids: &std::collections::HashSet<String>, fresh: Vec<MemoryFile>) {
        for bucket in self.by_namespace.values_mut() {
            bucket.retain(|f| f.frontmatter.id().is_none_or(|id| !ids.contains(id)));
        }
        for file in fresh {
            let namespace = file
                .frontmatter
                .get("namespace")
                .and_then(crate::js_json::JsonValue::as_str)
                .unwrap_or_default()
                .to_owned();
            let bucket = self.by_namespace.entry(namespace).or_default();
            let id = file.frontmatter.id().unwrap_or_default().to_owned();
            let at =
                bucket.partition_point(|f| f.frontmatter.id().unwrap_or_default() < id.as_str());
            bucket.insert(at, file);
        }
        self.by_namespace.retain(|_, bucket| !bucket.is_empty());
        self.ids.clear();
        for (namespace, bucket) in &self.by_namespace {
            for (idx, file) in bucket.iter().enumerate() {
                if let Some(id) = file.frontmatter.id() {
                    self.ids
                        .entry(id.to_owned())
                        .or_insert_with(|| (namespace.clone(), idx));
                }
            }
        }
    }

    pub fn replace(&mut self, file: MemoryFile) {
        for bucket in self.by_namespace.values_mut() {
            for entry in bucket.iter_mut() {
                if entry.frontmatter.id() == file.frontmatter.id() {
                    *entry = file.clone();
                    return;
                }
            }
        }
        self.push(file);
    }
}

impl MemorySource for MapSource {
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile> {
        let (ns, idx) = self.ids.get(id)?;
        self.by_namespace.get(ns)?.get(*idx).cloned()
    }

    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile> {
        self.by_namespace
            .get(namespace)
            .cloned()
            .unwrap_or_default()
    }

    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
        std::borrow::Cow::Borrowed(self.by_namespace.get(namespace).map_or(&[], Vec::as_slice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn file(id: &str, namespace: &str, content: &str) -> MemoryFile {
        MemoryFile {
            locator: format!("{namespace}/{id}.md"),
            frontmatter: MemoryFrontmatter::new(
                id,
                MemoryCategory::Fact,
                "2026-03-01T00:00:00.000Z",
                "2026-03-01T00:00:00.000Z",
                "test",
                namespace,
            ),
            content: content.to_owned(),
        }
    }

    #[test]
    fn the_map_source_answers_by_namespace_and_by_id() {
        let mut source = MapSource::new();
        source.push(file("a", "team", "one"));
        source.push(file("b", "team", "two"));
        source.push(file("c", "other", "three"));
        assert_eq!(
            source
                .read_all_memories("team")
                .iter()
                .map(|f| f.frontmatter.id().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(
            source.get_memory_by_id("c").map(|f| f.content),
            Some("three".to_owned())
        );
        assert_eq!(source.get_memory_by_id("missing"), None);
        assert!(source.read_all_memories("empty").is_empty());
    }

    #[test]
    fn a_duplicate_id_answers_the_first_record_in_namespace_then_read_order() {
        let mut source = MapSource::new();
        source.push(file("a", "zeta", "late namespace"));
        source.push(file("a", "beta", "first"));
        source.push(file("a", "beta", "second"));
        source.push(file("a", "alpha", "earliest namespace"));
        assert_eq!(
            source.get_memory_by_id("a").map(|f| f.content),
            Some("earliest namespace".to_owned())
        );
        source.replace(file("a", "alpha", "edited"));
        assert_eq!(
            source.get_memory_by_id("a").map(|f| f.content),
            Some("edited".to_owned())
        );
    }

    #[test]
    fn a_replacement_keeps_the_records_position() {
        let mut source = MapSource::new();
        source.push(file("a", "team", "one"));
        source.push(file("b", "team", "two"));
        source.replace(file("a", "team", "one edited"));
        let reads = source.read_all_memories("team");
        assert_eq!(
            reads.iter().map(|f| f.content.as_str()).collect::<Vec<_>>(),
            ["one edited", "two"]
        );
    }

    #[test]
    fn the_write_view_drops_the_locator_only() {
        let mut source = MapSource::new();
        source.push(file("a", "team", "one"));
        let writes = source.read_all_writes("team");
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].content, "one");
        assert_eq!(writes[0].frontmatter.id(), Some("a"));
    }
}
