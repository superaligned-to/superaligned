use std::collections::{BTreeMap, HashSet};

use bfm_core::access::AccessContext;
use bfm_core::json::num;
use bfm_core::pagination::PageRequest;
use bfm_core::search::collapse::{
    COLLAPSE_LEXICAL, CollapseOptions, CollapsibleRow, collapse_near_duplicates,
};
use bfm_core::source_turn::linked_turn_ids;
use bfm_core::temporal::{is_current, is_indexable};
use serde_json::Value;

use bfm_core::types::MemoryFile;
use bfm_store::port::{MemoryPatch, StorageLike};

use crate::fault::{Fault, ServiceCode};
use crate::import_admin::{DocumentView, ImportJob, list_documents};
use crate::vector_store::vector_store_for;

use super::agent::RecallOverrides;
use super::recall::RecallIn;
use super::{MemoryService, assert_safe_id, require_text};

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub text: Value,
    pub limit: Option<f64>,
    pub subject: Option<Value>,
    pub thread_id: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct ListRequest {
    pub page: PageRequest,
    pub search: Option<Value>,
    pub entity_ref: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct CountRequest {
    pub group_by: Value,
    pub category: Option<Value>,
    pub entity_ref: Option<Value>,
    pub since: Option<Value>,
    pub until: Option<Value>,
}

const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn locator_contained(locator: &str) -> bool {
    let absolute = locator.starts_with('/');
    let bad = locator.split('/').any(|s| s == ".." || s.is_empty());
    !(absolute || bad)
}

fn text_of(val: &Value) -> String {
    val.as_str().unwrap_or_default().to_owned()
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn search(
        &self,
        context: &AccessContext<'_>,
        req: &SearchRequest,
    ) -> Result<Vec<(String, String)>, Fault> {
        require_text("text", &req.text)?;
        if let Some(subject) = &req.subject {
            require_text("subject", subject)?;
        }
        if let Some(thread) = &req.thread_id {
            require_text("threadId", thread)?;
        }
        let mut recall_in = RecallIn::new(&text_of(&req.text));

        recall_in.overrides = RecallOverrides {
            limit: req.limit,
            ..RecallOverrides::default()
        };
        let result = Box::pin(self.recall(context, &recall_in)).await?;
        let mut out = Vec::new();
        for included in &result.result.included_memories {
            let Some(file) = self.storage.get_memory_by_id(&included.id, None).await? else {
                continue;
            };
            let fm = &file.frontmatter;
            if let Some(subject) = &req.subject
                && fm.get("subject") != Some(subject)
            {
                continue;
            }
            if let Some(thread) = &req.thread_id
                && fm.get("threadId") != Some(thread)
            {
                continue;
            }
            out.push((fm.id().unwrap_or_default().to_owned(), file.content.clone()));
        }
        Ok(out)
    }

    pub async fn duplicate_groups(
        &self,
        items: &[(String, String, String)],
    ) -> Result<BTreeMap<String, Vec<String>>, Fault> {
        if items.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut vectors: std::collections::HashMap<String, Vec<f64>> =
            std::collections::HashMap::new();
        if let Some(emb) = self.embeddings.as_deref() {
            let mut by_ns: Vec<(String, Vec<(String, String)>)> = Vec::new();
            for (id, content, ns) in items {
                match by_ns.iter_mut().find(|(n, _)| n == ns) {
                    Some((_, batch)) => batch.push((id.clone(), content.clone())),
                    None => by_ns.push((ns.clone(), vec![(id.clone(), content.clone())])),
                }
            }
            let space = emb.space().map_err(|e| Fault::unavailable(e.to_string()))?;
            for (ns, batch) in by_ns {
                let store = vector_store_for(&self.data_dir, &ns, &space);
                vectors.extend(store.vectors_for(&batch).await);
            }
        }
        let rows: Vec<CollapsibleRow> = items
            .iter()
            .map(|(id, content, _)| CollapsibleRow {
                id: id.clone(),
                content: content.clone(),
                vector: vectors.get(id).cloned(),
            })
            .collect();
        let cosine = self.ingest_policy().await?.semantic_dedup_threshold;
        Ok(collapse_near_duplicates(
            &rows,
            CollapseOptions {
                cosine,
                lexical: COLLAPSE_LEXICAL,
            },
        )
        .duplicates)
    }

    pub async fn get(
        &self,
        context: &AccessContext<'_>,
        raw_id: &Value,
    ) -> Result<MemoryFile, Fault> {
        let file = self.read(context, raw_id).await?;
        if !is_current(&file.frontmatter, (self.clock.wall_ms)()) {
            let id = file.frontmatter.id().unwrap_or_default();
            return Err(Fault::not_found(format!("no such memory: {id}")));
        }
        Ok(file)
    }

    /// A stored memory by id, current or replaced. Only a forgotten or
    /// archived record reads as missing.
    pub async fn read(
        &self,
        context: &AccessContext<'_>,
        raw_id: &Value,
    ) -> Result<MemoryFile, Fault> {
        let id = assert_safe_id(raw_id)?;
        let missing = || Fault::not_found(format!("no such memory: {id}"));
        let Some(file) = self.storage.get_memory_by_id(&id, None).await? else {
            return Err(missing());
        };
        let ns = file
            .frontmatter
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !context.can_read(ns) {
            return Err(missing());
        }
        if !locator_contained(&file.locator) {
            return Err(Fault::not_found(
                "memory resolves outside the data directory",
            ));
        }
        if !is_indexable(&file.frontmatter) {
            return Err(missing());
        }
        Ok(file)
    }

    pub async fn forget(&self, context: &AccessContext<'_>, raw_id: &Value) -> Result<(), Fault> {
        let file = self.get(context, raw_id).await?;
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !context.can_write(namespace) {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "memory namespace is not writable",
            ));
        }
        let id = file.frontmatter.id().unwrap_or_default().to_owned();
        let mut patch = MemoryPatch::new();
        patch.set("status", "forgotten");
        patch.set("forgottenAt", self.now());
        self.storage.update_memory(&id, &patch, &[]).await?;
        let ns = file
            .frontmatter
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let turns: HashSet<String> = linked_turn_ids(&file.frontmatter).into_iter().collect();
        self.drop_orphan_turns(ns, &turns).await;
        self.reindex(ns).await;
        Ok(())
    }

    async fn db_state(&self) -> (bool, Value) {
        let kv = |k: &str, v: Value| (k.to_owned(), v);
        match tokio::time::timeout(READY_TIMEOUT, self.storage.schema_version()).await {
            Ok(Ok(ver)) => {
                let cur = ver.is_none_or(|(have, want)| have == want);
                let mut db = vec![kv("ok", Value::Bool(cur))];
                if let Some((have, want)) = ver {
                    db.push(kv("schemaVersion", num(have as f64)));
                    db.push(kv("currentSchemaVersion", num(want as f64)));
                }
                (cur, Value::Object(db.into_iter().collect()))
            }
            _ => (
                false,
                Value::Object(
                    vec![
                        kv("ok", Value::Bool(false)),
                        kv("error", Value::String("database unreachable".to_owned())),
                    ]
                    .into_iter()
                    .collect(),
                ),
            ),
        }
    }

    pub async fn readiness(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        match tokio::time::timeout(READY_TIMEOUT, self.storage.schema_version()).await {
            Ok(Ok(Some((have, want)))) if have != want => out.push("schema_stale"),
            Ok(Ok(_)) => {}
            _ => out.push("database_unreachable"),
        }
        if self.embeddings.is_some() && self.is_warming() {
            out.push("embeddings_warming");
        }
        out
    }

    pub async fn health(&self) -> Value {
        let (ok, db) = self.db_state().await;
        Value::Object(
            vec![
                ("ok".to_owned(), Value::Bool(ok)),
                ("database".to_owned(), db),
            ]
            .into_iter()
            .collect(),
        )
    }

    pub async fn import_status(
        &self,
        context: &AccessContext<'_>,
        raw_id: &Value,
    ) -> Result<ImportJob, Fault> {
        let Value::String(id) = raw_id else {
            return Err(Fault::bad_request("jobId must be a string"));
        };
        let missing = || Fault::not_found(format!("no such import: {id}"));
        let job = self.imports.get(id).ok_or_else(missing)?;
        if !context.can_read(&job.namespace) {
            return Err(missing());
        }
        Ok(job)
    }

    pub async fn list_documents(
        &self,
        context: &AccessContext<'_>,
    ) -> Result<Vec<DocumentView>, Fault> {
        if !context.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "documents is not authorized",
            ));
        }
        list_documents(&self.data_dir, &*self.storage, context.write_namespace)
            .await
            .map_err(Fault::internal)
    }
}
