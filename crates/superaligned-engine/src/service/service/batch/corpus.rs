use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::core::content_hash::compute_hash;
use crate::core::entity_alias::normalize_entity;
use crate::core::supersession::{claim_key, spaces_of};
use crate::core::temporal::{is_current, is_indexable, iso_instant, parse_instant};
use crate::core::types::{MemoryFile, MemoryFrontmatter, MemoryStatus};
use crate::store::port::{MemoryPatch, StorageLike, StoreError};

pub(super) struct Corpus<'a> {
    namespace: &'a str,
    now_ms: f64,
    last_ms: f64,
    pub(super) files: Vec<MemoryFile>,
    by_hash: BTreeMap<String, String>,
    by_hash_all: BTreeMap<String, Vec<MemoryFile>>,
    categories_by_id: BTreeMap<String, String>,
    hashes: BTreeSet<String>,
    refs: BTreeSet<String>,
    seen: BTreeSet<String>,
    written: BTreeSet<String>,
}

pub(super) fn same_opt_instant(a: Option<&str>, b: Option<&str>) -> bool {
    match (
        a.map(str::trim).filter(|s| !s.is_empty()),
        b.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (None, None) => true,
        (Some(x), Some(y)) => match (parse_instant(x), parse_instant(y)) {
            (Some(xm), Some(ym)) => (xm - ym).abs() < 0.5,
            _ => x == y,
        },
        _ => false,
    }
}

fn text_key(h: &str, spaces: &BTreeSet<&str>) -> String {
    spaces
        .iter()
        .fold(h.to_owned(), |key, space| key + "\u{0}" + space)
}

fn eligible_window_match(fm: &MemoryFrontmatter) -> bool {
    is_indexable(fm)
        && fm.superseded_by().is_none()
        && fm.supersession_cause().is_none()
        && fm.get("retractedAt").is_none()
        && !matches!(
            fm.status(),
            Some(
                MemoryStatus::Superseded
                    | MemoryStatus::Retired
                    | MemoryStatus::Archived
                    | MemoryStatus::Forgotten
            )
        )
}

impl<'a> Corpus<'a> {
    pub(super) fn new(namespace: &'a str, now_ms: f64) -> Self {
        Self {
            namespace,
            now_ms,
            last_ms: f64::NEG_INFINITY,
            files: Vec::new(),
            by_hash: BTreeMap::new(),
            by_hash_all: BTreeMap::new(),
            categories_by_id: BTreeMap::new(),
            hashes: BTreeSet::new(),
            refs: BTreeSet::new(),
            seen: BTreeSet::new(),
            written: BTreeSet::new(),
        }
    }

    pub(super) fn last_ms(&self) -> f64 {
        self.last_ms
    }

    pub(super) fn stamp(&mut self, now: String, gap_ms: f64) -> (String, f64) {
        let now_ms = parse_instant(&now).unwrap_or(f64::NAN);
        let first_ms = self.last_ms + gap_ms;
        let (at, at_ms) = match iso_instant(first_ms) {
            Some(first) if now_ms < first_ms => (first, first_ms),
            _ => (now, now_ms),
        };
        self.now_ms = at_ms;
        self.last_ms = at_ms;
        (at, at_ms)
    }

    async fn fetch<S: StorageLike>(
        &mut self,
        st: &S,
        field: &'static str,
        val: &str,
    ) -> Result<(), StoreError> {
        for m in st.read_memories_where(self.namespace, field, val).await? {
            self.pin(&m);
        }
        Ok(())
    }

    pub(super) fn pin(&mut self, f: &MemoryFile) {
        let Some(id) = f.frontmatter.id() else {
            return;
        };
        if !self.seen.insert(id.to_owned()) {
            return;
        }
        if let Some(cat) = f.frontmatter.category_name()
            && !cat.is_empty()
        {
            self.categories_by_id.insert(id.to_owned(), cat.to_owned());
        }
        if f.frontmatter.get("namespace").and_then(Value::as_str) != Some(self.namespace) {
            return;
        }
        if is_indexable(&f.frontmatter) {
            self.by_hash_all
                .entry(compute_hash(&f.content))
                .or_default()
                .push(f.clone());
        }
        if is_current(&f.frontmatter, self.now_ms) {
            self.files.push(f.clone());
        }
    }

    pub(super) async fn pin_id<S: StorageLike>(
        &mut self,
        st: &S,
        id: &str,
    ) -> Result<(), StoreError> {
        if self.seen.contains(id) {
            return Ok(());
        }
        if let Some(f) = st.get_memory_by_id(id, Some(self.namespace)).await? {
            self.pin(&f);
        }
        Ok(())
    }

    pub(super) async fn load_hash<S: StorageLike>(
        &mut self,
        st: &S,
        h: &str,
    ) -> Result<(), StoreError> {
        if !self.hashes.insert(h.to_owned()) {
            return Ok(());
        }
        self.fetch(st, "contentHash", h).await?;
        for m in &self.files {
            let Some(id) = m.frontmatter.id() else {
                continue;
            };
            if self.written.contains(id) || compute_hash(&m.content) != h {
                continue;
            }
            let last = self
                .by_hash
                .entry(text_key(h, &spaces_of(&m.frontmatter)))
                .or_default();
            if id > last.as_str() {
                *last = id.to_owned();
            }
        }
        Ok(())
    }

    pub(super) async fn load_claims<S: StorageLike>(
        &mut self,
        st: &S,
        fm: &MemoryFrontmatter,
    ) -> Result<(), StoreError> {
        if claim_key(fm, None).is_none() {
            return Ok(());
        }
        let Some(e) = fm
            .get("entityRef")
            .and_then(Value::as_str)
            .map(normalize_entity)
            .filter(|e| !e.is_empty())
        else {
            return Ok(());
        };
        if !self.refs.insert(e.clone()) {
            return Ok(());
        }
        self.fetch(st, "entityRef", &e).await
    }

    pub(super) fn kept(&self, h: &str, spaces: &BTreeSet<&str>) -> Option<&String> {
        self.by_hash.get(&text_key(h, spaces))
    }

    pub(super) fn current(&self, id: &str) -> Option<&MemoryFile> {
        self.files.iter().find(|m| m.frontmatter.id() == Some(id))
    }

    pub(super) fn patch(&mut self, id: &str, patch: &MemoryPatch) {
        let all = self.by_hash_all.values_mut().flatten();
        for m in self.files.iter_mut().chain(all) {
            if m.frontmatter.id() == Some(id) {
                for (k, v) in patch.entries() {
                    m.frontmatter.set(k, v.clone());
                }
            }
        }
    }

    pub(super) fn kept_window(
        &self,
        h: &str,
        spaces: &BTreeSet<&str>,
        valid_at: Option<&str>,
        invalid_at: Option<&str>,
    ) -> Option<String> {
        self.by_hash_all
            .get(h)?
            .iter()
            .filter(|m| {
                eligible_window_match(&m.frontmatter)
                    && compute_hash(&m.content) == h
                    && spaces_of(&m.frontmatter) == *spaces
                    && same_opt_instant(m.frontmatter.valid_at(), valid_at)
                    && same_opt_instant(m.frontmatter.invalid_at(), invalid_at)
            })
            .filter_map(|m| m.frontmatter.id().map(str::to_owned))
            .max()
    }

    pub(super) fn category_of(&self, id: &str) -> Option<&str> {
        self.categories_by_id.get(id).map(String::as_str)
    }

    pub(super) fn has_id(&self, id: &str) -> bool {
        self.seen.contains(id) || self.written.contains(id)
    }

    pub(super) fn wrote(&mut self, h: String, file: MemoryFile) {
        let id = file.frontmatter.id().unwrap_or_default().to_owned();
        if let Some(cat) = file.frontmatter.category_name()
            && !cat.is_empty()
        {
            self.categories_by_id.insert(id.clone(), cat.to_owned());
        }
        self.seen.insert(id.clone());
        self.written.insert(id.clone());
        let current = is_current(&file.frontmatter, self.now_ms);
        self.by_hash_all
            .entry(h.clone())
            .or_default()
            .push(file.clone());
        if current {
            let key = text_key(&h, &spaces_of(&file.frontmatter));
            self.by_hash.insert(key, id);
            self.files.push(file);
        }
    }

    pub(super) async fn supersede<S: StorageLike>(
        &mut self,
        st: &S,
        f: &MemoryFile,
    ) -> Result<(), StoreError> {
        let h = compute_hash(&f.content);
        self.load_hash(st, &h).await?;
        let id = f.frontmatter.id();
        self.files.retain(|m| m.frontmatter.id() != id);
        if let Some(list) = self.by_hash_all.get_mut(&h) {
            list.retain(|m| m.frontmatter.id() != id);
        }
        if let Some(k) = self
            .by_hash
            .iter()
            .find(|(_, v)| Some(v.as_str()) == id)
            .map(|(k, _)| k.clone())
        {
            self.by_hash.remove(&k);
        }
        Ok(())
    }

    pub(super) async fn retract<S: StorageLike>(
        &mut self,
        st: &S,
        f: &MemoryFile,
    ) -> Result<(), StoreError> {
        self.pin(f);
        let h = compute_hash(&f.content);
        self.load_hash(st, &h).await?;
        let id = f.frontmatter.id();
        self.files.retain(|m| m.frontmatter.id() != id);
        if let Some(list) = self.by_hash_all.get_mut(&h) {
            list.retain(|m| m.frontmatter.id() != id);
        }
        self.by_hash
            .remove(&text_key(&h, &spaces_of(&f.frontmatter)));
        Ok(())
    }
}
