use crate::core::temporal::{is_indexable, parse_instant};
use crate::core::types::MemoryFile;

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

fn thread_target(file: &MemoryFile) -> Option<(&str, &str, &str)> {
    let id = file.frontmatter.id().filter(|s| !s.is_empty())?;
    let thread = thread_key_of(file)?;
    let namespace = file
        .frontmatter
        .get("namespace")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Some((id, namespace, thread))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ThreadOrder<'a>(Instant, Option<&'a str>);

#[derive(Clone, Copy, Debug)]
struct Instant(f64);

impl PartialEq for Instant {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0).is_eq()
    }
}

impl Eq for Instant {}

impl PartialOrd for Instant {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Instant {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

fn thread_order(m: &MemoryFile) -> ThreadOrder<'_> {
    ThreadOrder(
        Instant(
            m.frontmatter
                .created()
                .and_then(parse_instant)
                .unwrap_or(0.0),
        ),
        m.frontmatter.id(),
    )
}

type Threads = std::collections::HashMap<(String, String), Vec<(usize, bool)>>;

pub trait MemorySource {
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile>;

    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile>;

    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
        std::borrow::Cow::Owned(self.read_all_memories(namespace))
    }

    fn adjacent_thread_memories(&self, file: &MemoryFile) -> Vec<MemoryFile> {
        let Some((id, namespace, thread)) = thread_target(file) else {
            return Vec::new();
        };
        let all = self.memories(namespace);
        let mut siblings: Vec<&MemoryFile> = all
            .iter()
            .filter(|m| {
                thread_key_of(m) == Some(thread)
                    && (is_indexable(&m.frontmatter) || m.frontmatter.id() == Some(id))
            })
            .collect();
        siblings.sort_by_cached_key(|m| thread_order(m));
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
}

#[derive(Clone, Debug, Default)]
pub struct MapSource {
    by_namespace: std::collections::BTreeMap<String, Vec<MemoryFile>>,
    ids: std::collections::HashMap<String, (String, usize)>,
    threads: std::sync::OnceLock<Threads>,
}

impl MapSource {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn threads(&self) -> &Threads {
        self.threads.get_or_init(|| {
            let mut threads = Threads::new();
            for (namespace, bucket) in &self.by_namespace {
                for (idx, m) in bucket.iter().enumerate() {
                    if let Some(thread) = thread_key_of(m) {
                        threads
                            .entry((namespace.clone(), thread.to_owned()))
                            .or_default()
                            .push((idx, is_indexable(&m.frontmatter)));
                    }
                }
            }
            for ((namespace, _), members) in &mut threads {
                let bucket = &self.by_namespace[namespace];
                members.sort_by_cached_key(|(idx, _)| thread_order(&bucket[*idx]));
            }
            threads
        })
    }

    pub fn push(&mut self, file: MemoryFile) {
        self.threads = std::sync::OnceLock::new();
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

    pub fn replace(&mut self, file: MemoryFile) {
        let slot = file
            .frontmatter
            .id()
            .and_then(|id| self.ids.get(id))
            .and_then(|(ns, idx)| self.by_namespace.get_mut(ns)?.get_mut(*idx));
        if let Some(slot) = slot {
            *slot = file;
        }
    }

    #[must_use]
    pub fn into_files(self) -> Vec<MemoryFile> {
        self.by_namespace.into_values().flatten().collect()
    }

    pub fn patch(&mut self, ids: &std::collections::HashSet<String>, fresh: Vec<MemoryFile>) {
        self.threads = std::sync::OnceLock::new();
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

    fn adjacent_thread_memories(&self, file: &MemoryFile) -> Vec<MemoryFile> {
        let Some((id, namespace, thread)) = thread_target(file) else {
            return Vec::new();
        };
        let (Some(bucket), Some(members)) = (
            self.by_namespace.get(namespace),
            self.threads()
                .get(&(namespace.to_owned(), thread.to_owned())),
        ) else {
            return Vec::new();
        };
        let Some(pos) = members
            .iter()
            .position(|(idx, _)| bucket[*idx].frontmatter.id() == Some(id))
        else {
            return Vec::new();
        };
        let prev = members[..pos].iter().rev().find(|(_, ok)| *ok);
        let next = members[pos + 1..]
            .iter()
            .find(|(idx, ok)| *ok || bucket[*idx].frontmatter.id() == Some(id));
        prev.into_iter()
            .chain(next)
            .map(|(idx, _)| bucket[*idx].clone())
            .collect()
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

    struct Linear(MapSource);

    impl MemorySource for Linear {
        fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile> {
            self.0.get_memory_by_id(id)
        }

        fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile> {
            self.0.read_all_memories(namespace)
        }

        fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [MemoryFile]> {
            self.0.memories(namespace)
        }
    }

    fn ids(files: &[MemoryFile]) -> Vec<String> {
        files
            .iter()
            .filter_map(|m| m.frontmatter.id().map(str::to_owned))
            .collect()
    }

    #[test]
    fn adjacent_thread_memories_skip_hidden_siblings_but_still_place_a_hidden_target() {
        let make = |id: &str, minute: u32, status: Option<&str>| {
            let mut f = file(id, "team", id);
            f.frontmatter
                .set("created", format!("2026-03-01T10:{minute:02}:00.000Z"));
            f.frontmatter.set("threadId", "th-1");
            if let Some(status) = status {
                f.frontmatter.set("status", status);
            }
            f
        };
        let mut source = MapSource::new();
        let a = make("a", 0, None);
        let b = make("b", 1, Some("archived"));
        let c = make("c", 2, Some("forgotten"));
        let d = make("d", 3, None);
        for f in [&d, &c, &b, &a] {
            source.push(f.clone());
        }
        assert_eq!(ids(&source.adjacent_thread_memories(&a)), ["d"]);
        assert_eq!(ids(&source.adjacent_thread_memories(&c)), ["a", "d"]);
        source.patch(
            &std::collections::HashSet::from(["d".to_owned()]),
            vec![make("d", 3, Some("archived"))],
        );
        assert!(source.adjacent_thread_memories(&a).is_empty());
    }

    #[test]
    fn indexed_adjacent_thread_memories_match_the_linear_scan() {
        let mut seed: u64 = 0x5eed;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let mut source = MapSource::new();
        let mut files = Vec::new();
        for i in 0..400 {
            let namespace = ["team", "other"][usize::try_from(next(2)).unwrap_or(0)];
            let mut f = file(&format!("m{:03}", next(300)), namespace, &i.to_string());
            match next(4) {
                0 => {}
                1 => f.frontmatter.set("created", "not a date"),
                _ => f
                    .frontmatter
                    .set("created", format!("2026-03-01T10:{:02}:00.000Z", next(5))),
            }
            match next(3) {
                0 => f.frontmatter.set("threadId", format!(" th-{} ", next(4))),
                1 => f.frontmatter.set("sessionKey", format!("th-{}", next(4))),
                _ => {}
            }
            if next(4) == 0 {
                f.frontmatter.set("status", "archived");
            }
            source.push(f.clone());
            files.push(f);
        }
        let linear = Linear(source.clone());
        for f in &files {
            assert_eq!(
                ids(&source.adjacent_thread_memories(f)),
                ids(&linear.adjacent_thread_memories(f)),
                "{:?}",
                f.frontmatter.id()
            );
        }
    }
}
