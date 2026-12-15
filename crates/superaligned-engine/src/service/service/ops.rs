use std::collections::HashSet;

use crate::core::access::{Erase, Permit};
use crate::core::graph::types::GraphGcReport;
use crate::store::port::StorageLike;
use serde_json::Value;

use super::MemoryService;
use super::playbooks::{StalenessTrigger, dependency_and_guard_edge_types, node_label};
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
        let composite_spec = self.ontology.schema.composite_spec();
        let pre_trigger = if let Some(spec) = &composite_spec {
            let dep_guard_types = dependency_and_guard_edge_types(spec);
            if dep_guard_types.is_empty() {
                None
            } else {
                let incoming = self
                    .storage
                    .edges_to_types(&[id.to_owned()], &dep_guard_types)
                    .await?;
                if incoming.is_empty() {
                    None
                } else {
                    let summary = self
                        .storage
                        .node_by_id(id, None)
                        .await?
                        .map(|n| node_label(&n))
                        .unwrap_or_else(|| id.to_owned());
                    Some(StalenessTrigger {
                        incoming_edges: incoming,
                        summary,
                    })
                }
            }
        } else {
            None
        };
        let erased = self.storage.erase_node(id).await?;
        if !erased {
            return Ok(false);
        }
        if let (Some(spec), Some(trig)) = (&composite_spec, pre_trigger) {
            let mut closed_ids = HashSet::new();
            closed_ids.insert(id.to_owned());
            let now_iso = self.now();
            let _ = self
                .propagate_playbook_staleness_tx(spec, &[trig], &[], &closed_ids, &now_iso)
                .await?;
        }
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
            if let Ok(mut guard) = self.node_bm25.lock() {
                *guard = None;
            }
            let namespace = self.graph().as_str();
            self.projections.evict_namespace(namespace).await;
            self.reindex(namespace);
        }
        let rev = self.storage.graph_revision().await?.unwrap_or(0);
        Ok((u64::try_from(rev).unwrap_or(0), report))
    }
}
