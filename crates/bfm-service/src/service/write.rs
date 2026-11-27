//! Writing a memory: the request, the stored result and the agent tag.

use bfm_core::access::{Permit, Write};
use bfm_core::temporal::is_indexable;
use bfm_core::types::{MemoryFile, MemoryLink};
use bfm_store::idempotency::{has_fingerprint, record_fingerprint, write_lock_path};
use bfm_store::port::{MemoryPatch, StorageLike};
use bfm_store::registry::with_state_lock;
use serde_json::{Map, Value};

use crate::fault::Fault;

use crate::agent_identity::AgentIdentity;
use crate::persist::{ExtractedFact, PersistDeps, PersistRequest, Provenance, persist_facts};
use crate::provenance::{
    ATTRIBUTES_MAX, AttributePatch, LINKS_MAX, parse_attribute_patch, parse_links, parse_sources,
};
use crate::sanitize::{ScrubVerdict, screen_content, screen_value};

use super::MemoryService;

pub(super) const ATTRIBUTE_EDITS_MAX: usize = 50;

#[derive(Clone, Debug)]
pub struct WriteRequest {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub session_key: Option<String>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub sources: Option<Value>,
    pub links: Option<Value>,
    pub idempotency_key: Option<String>,
    pub agent: Option<AgentIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub id: String,
    pub duplicate: bool,
}

impl WriteRequest {
    #[must_use]
    pub fn new(content: &str, category: &str) -> Self {
        Self {
            content: content.to_owned(),
            category: category.to_owned(),
            subject: None,
            session_key: None,
            entity_ref: None,
            structured_attributes: None,
            sources: None,
            links: None,
            idempotency_key: None,
            agent: None,
        }
    }
}

pub fn tag_of(agent: Option<&AgentIdentity>) -> Option<String> {
    agent.map(|a| {
        serde_json::Value::Object(
            vec![
                ("kind".to_owned(), serde_json::Value::String(a.kind.clone())),
                ("id".to_owned(), serde_json::Value::String(a.id.clone())),
                (
                    "display_label".to_owned(),
                    a.display_label
                        .as_ref()
                        .map_or(serde_json::Value::Null, |label| {
                            serde_json::Value::String(label.clone())
                        }),
                ),
            ]
            .into_iter()
            .collect(),
        )
        .to_string()
    })
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn write(&self, p: Permit<'_, Write>, req: &WriteRequest) -> Result<Written, Fault> {
        let namespace = p.graph().as_str();
        let actor = p.actor();
        let namespaces = [namespace.to_owned()];
        let lock = write_lock_path(&self.data_dir, namespace);
        let (id, duplicate) = with_state_lock(&lock, || {
            self.write_inner(req, namespace, &namespaces, actor)
        })
        .await?;
        if !duplicate {
            self.reindex(namespace);
        }
        Ok(Written { id, duplicate })
    }

    async fn write_inner(
        &self,
        req: &WriteRequest,
        namespace: &str,
        namespaces: &[String],
        actor: &bfm_core::access::Actor,
    ) -> Result<(String, bool), Fault> {
        let fingerprint = req
            .idempotency_key
            .as_ref()
            .map(|k| format!("{}\u{0}{k}", namespace));
        if let Some(fp) = &fingerprint
            && has_fingerprint(&self.data_dir, fp).await?
        {
            return Ok((String::new(), true));
        }
        let session_key = req.session_key.as_deref().unwrap_or("direct");
        let provenance = self
            .provenance_of(req, session_key, namespace, namespaces)
            .await?;
        let policy = self.ingest_policy()?;
        let now = || self.now();
        let outcome = persist_facts(
            &PersistDeps {
                vocab: &policy.vocab,
                judge_fragment: policy.judge_fragment.as_deref(),
                storage: &*self.storage,
                vectors: None,
                embeddings: None,
                never_store: policy.never_store.clone(),
                semantic_dedup_threshold: policy.semantic_dedup_threshold,
                importance_threshold: None,
                judge: None,
                now: &now,
            },
            &PersistRequest {
                workspace: None,
                facts: vec![ExtractedFact {
                    content: req.content.clone(),
                    category: req.category.clone(),
                    subject: req.subject.clone(),
                    confidence: None,
                    entity_ref: req.entity_ref.clone(),
                    structured_attributes: req.structured_attributes.clone(),
                    tags: None,
                    when: None,
                    valid_at: None,
                    quote: None,
                    relations: Vec::new(),
                    links: Vec::new(),
                }],
                namespace: namespace.to_owned(),
                namespaces: namespaces.to_vec(),
                agent: tag_of(req.agent.as_ref()),
                session_key: session_key.to_owned(),
                source: "write".to_owned(),
                document_ref: None,
                chunk_hash: None,
                observed_at: None,
                provenance,
                actor: Some(actor.clone()),
                turns: Vec::new(),
            },
            &mut |_| {},
        )
        .await
        .map_err(Fault::internal)?;
        let Some(written) = outcome.written.first() else {
            let first = outcome.rejected.first();
            if let Some(r) = first
                && r.reason == "duplicate"
                && let Some(kept) = &r.kept_id
            {
                if let Some(fp) = &fingerprint {
                    record_fingerprint(&self.data_dir, fp).await?;
                }
                return Ok((kept.clone(), true));
            }
            let why = first.map_or("unknown", |r| r.reason.as_str());
            return Err(Fault::bad_request(format!("write refused: {why}")));
        };
        if let Some(fp) = &fingerprint {
            record_fingerprint(&self.data_dir, fp).await?;
        }
        let id = written.frontmatter.id().unwrap_or_default().to_owned();
        Ok((id, false))
    }

    pub(super) async fn provenance_of(
        &self,
        req: &WriteRequest,
        session_key: &str,
        namespace: &str,
        namespaces: &[String],
    ) -> Result<Provenance, Fault> {
        let sources = match &req.sources {
            Some(raw) => parse_sources(raw, session_key, &self.now())?,
            None => Vec::new(),
        };
        let links = match &req.links {
            Some(raw) => parse_links(raw, &self.vocab)?,
            None => Vec::new(),
        };
        for (i, link) in links.iter().enumerate() {
            self.link_target(i, link, namespaces).await?;
        }
        let mut turn_ids: Vec<String> = Vec::new();
        if sources.iter().any(|s| s.turn_id.is_some()) {
            self.sources.load(&self.data_dir, namespace).await?;
        }
        for id in sources.iter().filter_map(|s| s.turn_id.as_ref()) {
            if self.sources.has(namespace, id) && !turn_ids.contains(id) {
                turn_ids.push(id.clone());
            }
        }
        Ok(Provenance {
            sources,
            links,
            turn_ids,
        })
    }

    pub(super) async fn link_target(
        &self,
        i: usize,
        link: &MemoryLink,
        namespaces: &[String],
    ) -> Result<(), Fault> {
        let found = self.storage.get_memory_by_id(&link.target_id, None).await?;
        let readable = found.is_some_and(|f| {
            let ns = f.frontmatter.get("namespace").and_then(Value::as_str);
            is_indexable(&f.frontmatter) && ns.is_some_and(|ns| namespaces.iter().any(|n| n == ns))
        });
        if readable {
            return Ok(());
        }
        Err(Fault::bad_request(format!(
            "links[{i}].targetId names no stored memory: {}",
            link.target_id
        )))
    }

    pub async fn add_links(
        &self,
        p: Permit<'_, Write>,
        raw_id: &Value,
        raw_links: &Value,
    ) -> Result<MemoryFile, Fault> {
        let policy = self.ingest_policy()?;
        ensure_screened(screen_value(raw_links, &policy.never_store))?;
        let links = parse_links(raw_links, &self.vocab)?;
        let namespace = p.graph().as_str();
        let file = self.stored(namespace, raw_id).await?;
        let id = file.frontmatter.id().unwrap_or_default().to_owned();
        for (i, link) in links.iter().enumerate() {
            if link.target_id == id {
                return Err(Fault::bad_request(format!(
                    "links[{i}].targetId names the memory itself"
                )));
            }
            self.link_target(i, link, &[namespace.to_owned()]).await?;
        }
        let lock = write_lock_path(&self.data_dir, namespace);
        let (file, changed) = with_state_lock(&lock, || self.append_links(&id, &links)).await?;
        if changed {
            self.reindex(namespace);
        }
        Ok(file)
    }

    pub(super) async fn append_links(
        &self,
        id: &str,
        links: &[MemoryLink],
    ) -> Result<(MemoryFile, bool), Fault> {
        let missing = || Fault::not_found(format!("no such memory: {id}"));
        let file = self
            .storage
            .get_memory_by_id(id, None)
            .await?
            .ok_or_else(missing)?;
        let mut held = match file.frontmatter.get("links") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        let before = held.len();
        for link in links {
            let kind = link.kind.as_str();
            let dup = held.iter().any(|l| {
                l.get("kind").and_then(Value::as_str) == Some(kind)
                    && l.get("targetId").and_then(Value::as_str) == Some(link.target_id.as_str())
            });
            if !dup {
                held.push(serde_json::to_value(link).map_err(|e| Fault::internal(e.to_string()))?);
            }
        }
        if held.len() == before {
            return Ok((file, false));
        }
        if held.len() > LINKS_MAX {
            return Err(Fault::bad_request(format!(
                "a memory holds at most {LINKS_MAX} links"
            )));
        }
        let mut update = MemoryPatch::new();
        update.set("links", Value::Array(held));
        update.set("updated", self.now());
        let file = self
            .storage
            .update_memory(id, &update, &[])
            .await?
            .ok_or_else(missing)?;
        Ok((file, true))
    }

    pub async fn update_attributes(
        &self,
        p: Permit<'_, Write>,
        raw_id: &Value,
        raw_patch: &Value,
        agent: Option<&AgentIdentity>,
    ) -> Result<MemoryFile, Fault> {
        let policy = self.ingest_policy()?;
        ensure_screened(screen_value(raw_patch, &policy.never_store))?;
        if let Some(a) = agent {
            for field in Some(a.kind.as_str())
                .into_iter()
                .chain(Some(a.id.as_str()))
                .chain(a.display_label.as_deref())
            {
                ensure_screened(screen_content(field, &policy.never_store))?;
            }
        }
        let patch = parse_attribute_patch(raw_patch)?;
        let namespace = p.graph().as_str();
        let file = self.stored(namespace, raw_id).await?;
        let id = file.frontmatter.id().unwrap_or_default().to_owned();
        let lock = write_lock_path(&self.data_dir, namespace);
        let tag = tag_of(agent);
        let (file, changed) =
            with_state_lock(&lock, || self.patch_attributes(&id, &patch, tag)).await?;
        if changed {
            self.reindex(namespace);
        }
        Ok(file)
    }

    pub(super) async fn patch_attributes(
        &self,
        id: &str,
        patch: &AttributePatch,
        agent: Option<String>,
    ) -> Result<(MemoryFile, bool), Fault> {
        let missing = || Fault::not_found(format!("no such memory: {id}"));
        let file = self
            .storage
            .get_memory_by_id(id, None)
            .await?
            .ok_or_else(missing)?;
        let mut attrs: Map<String, Value> = match file.frontmatter.get("structuredAttributes") {
            Some(Value::Object(o)) => o.clone(),
            _ => Map::new(),
        };
        let mut set = Map::new();
        let mut removed = Vec::new();
        let mut previous = Map::new();
        for (key, val) in &patch.set {
            let val = Value::String(val.clone());
            let old = attrs.insert(key.clone(), val.clone());
            if old.as_ref() == Some(&val) {
                continue;
            }
            set.insert(key.clone(), val);
            if let Some(old) = old {
                previous.insert(key.clone(), old);
            }
        }
        for key in &patch.removed {
            if let Some(old) = attrs.remove(key) {
                removed.push(Value::String(key.clone()));
                previous.insert(key.clone(), old);
            }
        }
        if set.is_empty() && removed.is_empty() {
            return Ok((file, false));
        }
        if attrs.len() > ATTRIBUTES_MAX {
            return Err(Fault::bad_request(format!(
                "a memory holds at most {ATTRIBUTES_MAX} structuredAttributes"
            )));
        }
        let now = self.now();
        let mut edit = Map::new();
        edit.insert("at".to_owned(), Value::String(now.clone()));
        if let Some(agent) = agent {
            edit.insert("agent".to_owned(), Value::String(agent));
        }
        edit.insert("set".to_owned(), Value::Object(set));
        edit.insert("removed".to_owned(), Value::Array(removed));
        edit.insert("previous".to_owned(), Value::Object(previous));
        let mut edits = match file.frontmatter.get("attributeEdits") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        edits.push(Value::Object(edit));
        let excess = edits.len().saturating_sub(ATTRIBUTE_EDITS_MAX);
        edits.drain(..excess);
        let mut update = MemoryPatch::new();
        update.set("structuredAttributes", Value::Object(attrs));
        update.set("attributeEdits", Value::Array(edits));
        update.set("updated", now);
        let file = self
            .storage
            .update_memory(id, &update, &[])
            .await?
            .ok_or_else(missing)?;
        Ok((file, true))
    }
}

pub(crate) fn ensure_screened(verdict: ScrubVerdict) -> Result<(), Fault> {
    if verdict.store {
        return Ok(());
    }
    let reason = verdict.reason.unwrap_or_else(|| "refused".to_owned());
    Err(Fault::bad_request(format!("write refused: {reason}")))
}
