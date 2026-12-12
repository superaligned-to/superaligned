use crate::core::access::{Erase, Permit};
use crate::core::graph::types::GraphGcReport;
use crate::store::port::StorageLike;
use serde_json::Value;

use super::MemoryService;
use crate::service::fault::Fault;

impl<S: StorageLike + 'static> MemoryService<S> {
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
        self.embeddings.remove_id(&namespace, id);
        self.projections.evict_namespace(&namespace).await;
        self.reindex(&namespace);
        Ok(true)
    }

    pub async fn gc(
        &self,
        p: Permit<'_, Erase>,
        dry_run: bool,
    ) -> Result<(u64, GraphGcReport), Fault> {
        self.check_graph(p)?;
        let report = self.storage.graph_gc(&self.vocab, dry_run).await?;
        if !dry_run && report.has_changes() {
            self.invalidate_ontology_cache();
            if let Ok(mut guard) = self.node_bm25.lock() {
                *guard = None;
            }
            let namespace = self.graph().as_str();
            self.embeddings.clear_memory_index(namespace);
            self.projections.evict_namespace(namespace).await;
            self.reindex(namespace);
        }
        let rev = self.storage.graph_revision().await?.unwrap_or(0);
        Ok((u64::try_from(rev).unwrap_or(0), report))
    }
}
