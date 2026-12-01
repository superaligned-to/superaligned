//! Operator actions: node erasure.

use crate::core::access::{Erase, Permit};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::MemoryService;
use crate::service::fault::Fault;

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Erases every version of node `id`, its vectors across all
    /// spaces and its derived entries, and invalidates any cached compiled
    /// ontology for this graph, leaving a content-free tombstone.
    pub async fn erase_node(&self, p: Permit<'_, Erase>, id: &str) -> Result<bool, Fault> {
        let namespace = p.graph().as_str().to_owned();
        if id.trim().is_empty() {
            return Err(Fault::bad_request("id must be a non-empty string"));
        }
        let versions = self.storage.node_versions(id).await?;
        let has_declared_ns = versions.iter().any(|file| {
            file.frontmatter
                .get("namespace")
                .and_then(Value::as_str)
                .is_some()
        });
        if has_declared_ns
            && !versions.iter().any(|file| {
                file.frontmatter.get("namespace").and_then(Value::as_str)
                    == Some(namespace.as_str())
            })
        {
            return Ok(false);
        }
        let erased = self.storage.erase_node(id).await?;
        if !erased {
            return Ok(false);
        }
        self.invalidate_ontology_cache();
        self.projections.evict_namespace(&namespace).await;
        self.reindex(&namespace);
        Ok(true)
    }
}
