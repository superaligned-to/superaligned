use std::collections::{HashMap, HashSet};

use crate::core::access::{Erase, Permit};
use crate::core::graph::types::{Edge, GraphGcReport};
use crate::core::ontology::MutationTrigger;
use crate::store::port::StorageLike;
use serde_json::Value;

use super::MemoryService;
use super::playbooks::node_label;
use super::rules::{CapturedMutation, close_rule_edge_types};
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
        let rules = self.ontology.schema.rules();
        let close_edge_types = close_rule_edge_types(rules);
        let pre_close = if !close_edge_types.is_empty() {
            let incoming = self
                .storage
                .edges_to_types(&[id.to_owned()], &close_edge_types)
                .await?;
            let label = if incoming.is_empty() {
                None
            } else {
                self.storage
                    .node_by_id(id, None)
                    .await?
                    .map(|n| node_label(&n))
            };
            Some((incoming, label))
        } else {
            None
        };
        let erased = self.storage.erase_node(id).await?;
        if !erased {
            return Ok(false);
        }
        if let Some((incoming, label)) = pre_close {
            let mut pre_captured_by_dst: HashMap<String, Vec<Edge>> = HashMap::new();
            if !incoming.is_empty() {
                pre_captured_by_dst.insert(id.to_owned(), incoming);
            }
            let mutations = vec![CapturedMutation {
                trigger: MutationTrigger::NodeClosed,
                node_id: id.to_owned(),
                label,
            }];
            let mut closed_ids = HashSet::new();
            closed_ids.insert(id.to_owned());
            let now_iso = self.now();
            let _ = self
                .execute_reactive_rules_tx(
                    rules,
                    &mutations,
                    &pre_captured_by_dst,
                    &closed_ids,
                    &now_iso,
                )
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
