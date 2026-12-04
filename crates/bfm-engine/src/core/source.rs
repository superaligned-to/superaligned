use crate::core::temporal::{is_indexable, parse_instant};
use crate::core::types::{MemoryFile, MemoryWrite};

fn thread_key_of(file: &MemoryFile) -> Option<&str> {
    file.frontmatter
        .get("threadId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            file.frontmatter
                .get("sessionKey")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

pub trait MemorySource {
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile>;

    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile>;

    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
        std::borrow::Cow::Owned(self.read_all_memories(namespace))
    }

    fn adjacent_thread_memories(&self, file: &MemoryFile) -> Vec<MemoryFile> {
        let Some(id) = file.frontmatter.id().filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let Some(thread) = thread_key_of(file) else {
            return Vec::new();
        };
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let all = self.memories(namespace);
        let mut siblings: Vec<&MemoryFile> = all
            .iter()
            .filter(|m| {
                thread_key_of(m) == Some(thread)
                    && (is_indexable(&m.frontmatter) || m.frontmatter.id() == Some(id))
            })
            .collect();
        siblings.sort_by(|a, b| {
            let at = a
                .frontmatter
                .created()
                .and_then(parse_instant)
                .unwrap_or(0.0);
            let bt = b
                .frontmatter
                .created()
                .and_then(parse_instant)
                .unwrap_or(0.0);
            at.total_cmp(&bt)
                .then_with(|| a.frontmatter.id().cmp(&b.frontmatter.id()))
        });
        let Some(pos) = siblings.iter().position(|m| m.frontmatter.id() == Some(id)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(prev) = pos.checked_sub(1).and_then(|i| siblings.get(i)) {
            out.push((*prev).clone());
        }
        if let Some(next) = siblings.get(pos + 1) {
            out.push((*next).clone());
        }
        out
    }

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

    pub fn push(&mut self, file: MemoryFile) {
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(serde_json::Value::as_str)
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

    pub fn patch(&mut self, ids: &std::collections::HashSet<String>, fresh: Vec<MemoryFile>) {
        for bucket in self.by_namespace.values_mut() {
            bucket.retain(|f| f.frontmatter.id().is_none_or(|id| !ids.contains(id)));
        }
        for file in fresh {
            let namespace = file
                .frontmatter
                .get("namespace")
                .and_then(serde_json::Value::as_str)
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
    use crate::core::types::MemoryFrontmatter;

    fn file(id: &str, namespace: &str, content: &str) -> MemoryFile {
        MemoryFile {
            locator: format!("{namespace}/{id}.md"),
            frontmatter: MemoryFrontmatter::new(
                id,
                "fact",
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

    #[test]
    fn adjacent_thread_memories_orders_by_created_then_id_and_falls_back_to_session_key() {
        let make = |id: &str, created: &str, key: &str, val: &str| {
            let mut f = file(id, "team", id);
            f.frontmatter.set("created", created);
            f.frontmatter.set(key, val);
            f
        };
        let mut source = MapSource::new();
        let t0 = make("t0", "2026-03-01T10:00:00.000Z", "threadId", "th-1");
        let t1 = make("t1", "2026-03-01T10:01:00.000Z", "threadId", "th-1");
        let t2 = make("t2", "2026-03-01T10:02:00.000Z", "threadId", "th-1");
        let t3 = make("t3", "2026-03-01T10:03:00.000Z", "threadId", "th-1");
        let s0 = make("s0", "2026-03-01T10:00:00.000Z", "sessionKey", "sk-1");
        let s1 = make("s1", "2026-03-01T10:01:00.000Z", "sessionKey", "sk-1");
        for f in [&t3, &t0, &t2, &t1, &s1, &s0] {
            source.push(f.clone());
        }
        let adj: Vec<String> = source
            .adjacent_thread_memories(&t1)
            .into_iter()
            .filter_map(|m| m.frontmatter.id().map(str::to_owned))
            .collect();
        assert_eq!(adj, ["t0", "t2"]);

        let sess_adj: Vec<String> = source
            .adjacent_thread_memories(&s0)
            .into_iter()
            .filter_map(|m| m.frontmatter.id().map(str::to_owned))
            .collect();
        assert_eq!(sess_adj, ["s1"]);
    }
}
