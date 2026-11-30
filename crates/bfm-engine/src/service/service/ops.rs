//! Operator actions: node erasure.

use std::path::Path;

use crate::core::access::{Erase, Permit};
use crate::core::log;
use crate::store::port::StorageLike;
use crate::store::registry::vector_store_at;
use serde_json::Value;

use super::MemoryService;
use crate::service::embeddings::Embeddings;
use crate::service::embeddings::vector_store::vector_store_for;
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
        let ids = vec![id.to_owned()];
        if let Err(reason) =
            forget_node_vectors(&self.data_dir, self.embeddings.as_deref(), &ids).await
        {
            log::warn(
                "service",
                "erase_node could not forget node vectors",
                &[
                    ("namespace", Value::String(namespace.clone())),
                    ("reason", Value::String(reason)),
                ],
            );
        }
        self.invalidate_ontology_cache();
        self.projections.evict_namespace(&namespace).await;
        self.reindex(&namespace);
        Ok(true)
    }
}

async fn forget_node_vectors(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    ids: &[String],
) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    if let Some(db) = vector_store_at(data_dir) {
        for id in ids {
            db.forget(id).await.map_err(|err| err.to_string())?;
        }
        return Ok(());
    }
    if let Some(embeddings) = embeddings {
        let space = embeddings.space().map_err(|err| err.to_string())?;
        let vectors = vector_store_for(data_dir, &space);
        for id in ids {
            vectors.forget(id).await;
        }
    }
    Ok(())
}
