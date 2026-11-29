//! Operator actions: node erasure.

use std::collections::HashSet;
use std::path::Path;

use crate::core::access::{Erase, Permit};
use crate::core::log;
use crate::core::source_turn::linked_turn_ids;
use crate::core::types::MemoryFile;
use crate::store::port::StorageLike;
use crate::store::registry::vector_store_at;
use crate::store::vectors::Owner;
use serde_json::Value;

use super::MemoryService;
use crate::service::audit::{AuditEntry, append_audit_strict, scrub_audit};
use crate::service::correction::ledger::erase_corrections;
use crate::service::embeddings::Embeddings;
use crate::service::embeddings::vector_store::vector_store_for;
use crate::service::fault::Fault;
use crate::service::ingest_log::scrub_ingest_log;
use crate::service::recall::log::scrub_recall_log;

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Erases every version of node `id`, its node and turn vectors across all
    /// spaces, its derived ledger and log entries, and invalidates any cached
    /// compiled ontology for this graph, leaving a content-free tombstone and
    /// writing a redacted audit entry.
    ///
    /// Point-in-time backups taken before erase runs are not modified
    /// retroactively and retain the erased content until those backup
    /// snapshots expire or are deleted.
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
        let mut artifacts = EraseArtifacts::default();
        artifacts.extend(&versions);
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
        self.finish_erase_cleanup(&namespace, &ids, artifacts)
            .await?;
        append_audit_strict(
            &self.cfg.data_dir,
            &AuditEntry {
                at: self.now(),
                actor: p.actor().clone(),
                graph: namespace.clone(),
                key: "node.erase".to_owned(),
                from: serde_json::json!({ "id": "[erased]" }),
                to: serde_json::json!({ "erased": true }),
            },
        )
        .await?;
        Ok(true)
    }

    async fn finish_erase_cleanup(
        &self,
        namespace: &str,
        ids: &[String],
        mut artifacts: EraseArtifacts,
    ) -> Result<(), Fault> {
        let (orphans, orphan_details) = self.drop_orphan_turns(namespace, &artifacts.turns).await;
        for text in orphan_details.texts {
            let trimmed = text.trim();
            if !trimmed.is_empty() && !artifacts.needles.iter().any(|n| n == trimmed) {
                artifacts.needles.push(trimmed.to_owned());
            }
        }
        for session in orphan_details.sessions {
            if !artifacts.sessions.iter().any(|s| s == &session) {
                artifacts.sessions.push(session);
            }
        }
        erase_corrections(&self.data_dir, ids, &artifacts.needles, &artifacts.sessions).await;
        scrub_recall_log(&self.data_dir, namespace, ids, &artifacts.needles).await;
        scrub_ingest_log(&self.data_dir, namespace, ids, &orphans, &artifacts.needles).await;
        scrub_audit(&self.cfg.data_dir, ids, &artifacts.needles).await?;
        let scoped_dir = self.data_dir.to_string_lossy();
        if Path::new(scoped_dir.as_ref()) != Path::new(&self.cfg.data_dir) {
            scrub_audit(scoped_dir.as_ref(), ids, &artifacts.needles).await?;
        }
        self.invalidate_ontology_cache();
        self.projections.evict_namespace(namespace).await;
        self.reindex(namespace);
        Ok(())
    }
}

fn push_unique(dest: &mut Vec<String>, val: &str) {
    let trimmed = val.trim();
    if !trimmed.is_empty() && !dest.iter().any(|existing| existing == trimmed) {
        dest.push(trimmed.to_owned());
    }
}

fn collect_erase_metadata(
    versions: &[MemoryFile],
    needles: &mut Vec<String>,
    sessions: &mut Vec<String>,
) {
    for file in versions {
        push_unique(needles, &file.content);
        for key in ["title", "summary", "slug"] {
            if let Some(val) = file
                .frontmatter
                .get(key)
                .and_then(serde_json::Value::as_str)
            {
                push_unique(needles, val);
            }
        }
        for key in ["sessionKey", "session_key"] {
            if let Some(val) = file
                .frontmatter
                .get(key)
                .and_then(serde_json::Value::as_str)
                && val.trim() != "direct"
            {
                push_unique(sessions, val);
            }
        }
        if let Some(sources) = file
            .frontmatter
            .get("sources")
            .and_then(serde_json::Value::as_array)
        {
            for src in sources {
                if let Some(obj) = src.as_object() {
                    if let Some(quote) = obj.get("quote").and_then(serde_json::Value::as_str) {
                        push_unique(needles, quote);
                    }
                    for key in ["sessionKey", "session_key"] {
                        if let Some(s) = obj.get(key).and_then(serde_json::Value::as_str)
                            && s.trim() != "direct"
                        {
                            push_unique(sessions, s);
                        }
                    }
                }
            }
        }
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
            db.forget(Owner::Node, id)
                .await
                .map_err(|err| err.to_string())?;
        }
        return Ok(());
    }
    if let Some(embeddings) = embeddings {
        let space = embeddings.space().map_err(|err| err.to_string())?;
        let vectors = vector_store_for(data_dir, Owner::Node, &space);
        for id in ids {
            vectors.forget(id).await;
        }
    }
    Ok(())
}

#[derive(Default)]
struct EraseArtifacts {
    turns: HashSet<String>,
    needles: Vec<String>,
    sessions: Vec<String>,
}

impl EraseArtifacts {
    fn extend(&mut self, versions: &[MemoryFile]) {
        for file in versions {
            self.turns.extend(linked_turn_ids(&file.frontmatter));
        }
        collect_erase_metadata(versions, &mut self.needles, &mut self.sessions);
    }
}
