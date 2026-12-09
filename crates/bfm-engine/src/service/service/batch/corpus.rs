use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::core::content_hash::compute_hash;
use crate::core::entity_alias::normalize_entity;
use crate::core::supersession::claim_key;
use crate::core::temporal::is_current;
use crate::core::types::{MemoryFile, MemoryFrontmatter};
use crate::store::port::{StorageLike, StoreError};

pub(super) struct Corpus<'a> {
    namespace: &'a str,
    now_ms: f64,
    pub(super) files: Vec<MemoryFile>,
    by_hash: BTreeMap<String, String>,
    hashes: BTreeSet<String>,
    refs: BTreeSet<String>,
    seen: BTreeSet<String>,
    written: BTreeSet<String>,
}

impl<'a> Corpus<'a> {
    pub(super) fn new(namespace: &'a str, now_ms: f64) -> Self {
        Self {
            namespace,
            now_ms,
            files: Vec::new(),
            by_hash: BTreeMap::new(),
            hashes: BTreeSet::new(),
            refs: BTreeSet::new(),
            seen: BTreeSet::new(),
            written: BTreeSet::new(),
        }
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
        if f.frontmatter.get("namespace").and_then(Value::as_str) == Some(self.namespace)
            && is_current(&f.frontmatter, self.now_ms)
        {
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
        let last = self
            .files
            .iter()
            .filter_map(|m| m.frontmatter.id().map(|id| (id, m)))
            .filter(|(id, m)| !self.written.contains(*id) && compute_hash(&m.content) == h)
            .map(|(id, _)| id)
            .max();
        if let Some(id) = last {
            self.by_hash.insert(h.to_owned(), id.to_owned());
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

    pub(super) fn kept(&self, h: &str) -> Option<&String> {
        self.by_hash.get(h)
    }

    pub(super) fn wrote(&mut self, h: String, id: &str) {
        self.by_hash.insert(h, id.to_owned());
        self.seen.insert(id.to_owned());
        self.written.insert(id.to_owned());
    }

    pub(super) async fn supersede<S: StorageLike>(
        &mut self,
        st: &S,
        f: &MemoryFile,
    ) -> Result<(), StoreError> {
        self.load_hash(st, &compute_hash(&f.content)).await?;
        let id = f.frontmatter.id();
        self.files.retain(|m| m.frontmatter.id() != id);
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
        self.by_hash.remove(&h);
        Ok(())
    }
}
