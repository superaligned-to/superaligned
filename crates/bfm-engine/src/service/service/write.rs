//! Write helpers shared by the mutation batch path and screening gates.

use crate::core::temporal::is_indexable;
use crate::core::types::{MemoryFile, MemoryLink};
use crate::store::port::{MemoryPatch, StorageLike};
use serde_json::{Map, Value};

use crate::service::agent_identity::AgentIdentity;
use crate::service::fault::Fault;
use crate::service::provenance::{ATTRIBUTES_MAX, AttributePatch, LINKS_MAX};
use crate::service::sanitize::ScrubVerdict;

use super::MemoryService;

pub(super) const ATTRIBUTE_EDITS_MAX: usize = 50;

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
