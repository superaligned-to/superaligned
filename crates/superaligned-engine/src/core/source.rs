use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    idx: usize,
    indexable: bool,
    id_hash: u64,
}

impl Member {
    fn new(idx: usize, file: &MemoryFile) -> Self {
        Self {
            idx,
            indexable: is_indexable(&file.frontmatter),
            id_hash: hash_of(file.frontmatter.id()),
        }
    }
}

fn hash_of(id: Option<&str>) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

type Threads = std::collections::HashMap<(String, String), Vec<Member>>;

pub trait MemorySource {
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile>;

    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile>;

    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [Arc<MemoryFile>]> {
        std::borrow::Cow::Owned(
            self.read_all_memories(namespace)
                .into_iter()
                .map(Arc::new)
                .collect(),
        )
    }

    fn adjacent_thread_memories(&self, file: &MemoryFile) -> Vec<MemoryFile> {
        let Some((id, namespace, thread)) = thread_target(file) else {
            return Vec::new();
        };
        let all = self.memories(namespace);
        let mut siblings: Vec<&MemoryFile> = all
            .iter()
            .map(Arc::as_ref)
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
    by_namespace: std::collections::BTreeMap<String, Vec<Arc<MemoryFile>>>,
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
                            .push(Member::new(idx, m));
                    }
                }
            }
            for ((namespace, _), members) in &mut threads {
                let bucket = &self.by_namespace[namespace];
                members.sort_by_cached_key(|m| thread_order(&bucket[m.idx]));
            }
            threads
        })
    }

    pub fn push(&mut self, file: impl Into<Arc<MemoryFile>>) {
        let file = file.into();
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
            *slot = Arc::new(file);
        }
    }

    #[must_use]
    pub fn into_files(self) -> Vec<Arc<MemoryFile>> {
        self.by_namespace.into_values().flatten().collect()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&MemoryFile> {
        let (ns, idx) = self.ids.get(id)?;
        self.by_namespace.get(ns)?.get(*idx).map(Arc::as_ref)
    }

    pub fn patch(
        &mut self,
        ids: &std::collections::HashSet<String>,
        fresh: Vec<MemoryFile>,
    ) -> Vec<Arc<MemoryFile>> {
        let mut shifts: std::collections::BTreeMap<String, Shift> =
            std::collections::BTreeMap::new();
        for id in ids {
            if let Some((namespace, idx)) = self.ids.remove(id) {
                shifts.entry(namespace).or_default().removed.push(idx);
            }
        }
        let mut gone = Vec::new();
        for (namespace, shift) in &mut shifts {
            shift.removed.sort_unstable();
            if let Some(bucket) = self.by_namespace.get_mut(namespace) {
                let mut places = 0..;
                gone.extend(bucket.extract_if(.., |_| {
                    places
                        .next()
                        .is_some_and(|idx| shift.removed.binary_search(&idx).is_ok())
                }));
            }
        }
        let mut placed: std::collections::BTreeMap<String, Vec<(usize, MemoryFile)>> =
            std::collections::BTreeMap::new();
        for file in fresh {
            let namespace = file
                .frontmatter
                .get("namespace")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let at = self.by_namespace.get(namespace).map_or(0, |bucket| {
                bucket.partition_point(|f| f.frontmatter.id() < file.frontmatter.id())
            });
            placed
                .entry(namespace.to_owned())
                .or_default()
                .push((at, file));
        }
        for (namespace, mut files) in placed {
            files.sort_by(|(a, x), (b, y)| {
                a.cmp(b)
                    .then_with(|| x.frontmatter.id().cmp(&y.frontmatter.id()))
            });
            let bucket = self.by_namespace.entry(namespace.clone()).or_default();
            let shift = shifts.entry(namespace).or_default();
            for (before, (at, file)) in files.into_iter().enumerate() {
                bucket.insert(at + before, Arc::new(file));
                shift.added.push(at);
            }
        }
        self.by_namespace.retain(|_, bucket| !bucket.is_empty());
        self.renumber(&shifts);
        gone
    }

    fn renumber(&mut self, shifts: &std::collections::BTreeMap<String, Shift>) {
        for (namespace, idx) in self.ids.values_mut() {
            if let Some(to) = shifts.get(namespace).and_then(|shift| shift.moved(*idx)) {
                *idx = to;
            }
        }
        let mut threads = self.threads.get_mut();
        if let Some(threads) = &mut threads {
            threads.retain(|(namespace, _), members| {
                if let Some(shift) = shifts.get(namespace) {
                    members.retain_mut(|m| match shift.moved(m.idx) {
                        Some(to) => {
                            m.idx = to;
                            true
                        }
                        None => false,
                    });
                }
                !members.is_empty()
            });
        }
        for (namespace, shift) in shifts {
            for (before, at) in shift.added.iter().enumerate() {
                let bucket = &self.by_namespace[namespace];
                let idx = at + before;
                let file = &bucket[idx];
                if let Some(id) = file.frontmatter.id() {
                    self.ids.insert(id.to_owned(), (namespace.clone(), idx));
                }
                if let Some(threads) = &mut threads
                    && let Some(thread) = thread_key_of(file)
                {
                    let members = threads
                        .entry((namespace.clone(), thread.to_owned()))
                        .or_default();
                    let order = thread_order(file);
                    let place = members.partition_point(|m| thread_order(&bucket[m.idx]) < order);
                    members.insert(place, Member::new(idx, file));
                }
            }
        }
    }
}

#[cfg(test)]
impl PartialEq for MapSource {
    fn eq(&self, other: &Self) -> bool {
        self.by_namespace == other.by_namespace
            && self.ids == other.ids
            && self.threads() == other.threads()
    }
}

#[derive(Default)]
struct Shift {
    removed: Vec<usize>,
    added: Vec<usize>,
}

impl Shift {
    fn moved(&self, idx: usize) -> Option<usize> {
        let removed_before = self.removed.binary_search(&idx).err()?;
        let kept = idx - removed_before;
        Some(kept + self.added.partition_point(|at| *at <= kept))
    }
}

impl MemorySource for MapSource {
    fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile> {
        self.get(id).cloned()
    }

    fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile> {
        self.by_namespace
            .get(namespace)
            .into_iter()
            .flatten()
            .map(|file| MemoryFile::clone(file))
            .collect()
    }

    fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [Arc<MemoryFile>]> {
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
        let id_hash = hash_of(Some(id));
        let is_target =
            |m: &Member| m.id_hash == id_hash && bucket[m.idx].frontmatter.id() == Some(id);
        let Some(pos) = members.iter().position(is_target) else {
            return Vec::new();
        };
        let prev = members[..pos].iter().rev().find(|m| m.indexable);
        let next = members[pos + 1..]
            .iter()
            .find(|m| m.indexable || is_target(m));
        prev.into_iter()
            .chain(next)
            .map(|m| MemoryFile::clone(&bucket[m.idx]))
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

        fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [Arc<MemoryFile>]> {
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
