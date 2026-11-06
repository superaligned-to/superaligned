use std::collections::BTreeMap;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::pagination::PageRequest;
use memory_core::search::collapse::{
    COLLAPSE_LEXICAL, CollapseOptions, CollapsibleRow, collapse_near_duplicates,
};
use memory_core::temporal::is_current;

use memory_core::types::MemoryFile;
use memory_store::port::{MemoryPatch, StorageLike};

use crate::fault::{Fault, ServiceCode};
use crate::import_admin::{DocumentView, ImportJob, list_documents};
use crate::import_sources::IMPORT_SOURCE_KINDS;
use crate::janitor::admin::{RunView, list_runs, view_run};
use crate::janitor::ledger::LedgerEntry;
use crate::vector_store::vector_store_for;

use super::agent::{RecallOverrides, clamp};
use super::recall::RecallIn;
use super::{MemoryService, assert_safe_id, require_text};

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub text: JsonValue,
    pub limit: Option<f64>,
    pub subject: Option<JsonValue>,
    pub thread_id: Option<JsonValue>,
}

#[derive(Clone, Debug)]
pub struct ListRequest {
    pub page: PageRequest,
    pub search: Option<JsonValue>,
    pub entity_ref: Option<JsonValue>,
}

#[derive(Clone, Debug)]
pub struct CountRequest {
    pub group_by: JsonValue,
    pub namespace: Option<JsonValue>,
    pub category: Option<JsonValue>,
    pub entity_ref: Option<JsonValue>,
    pub since: Option<JsonValue>,
    pub until: Option<JsonValue>,
}

fn locator_contained(locator: &str) -> bool {
    let absolute = locator.starts_with('/');
    let bad = locator.split('/').any(|s| s == ".." || s.is_empty());
    !(absolute || bad)
}

fn text_of(val: &JsonValue) -> String {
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
            let space = emb.space().map_err(|e| Fault::internal(e.to_string()))?;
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
        raw_id: &JsonValue,
    ) -> Result<MemoryFile, Fault> {
        let id = assert_safe_id(raw_id)?;
        let missing = || Fault::not_found(format!("no such memory: {id}"));
        let Some(file) = self.storage.get_memory_by_id(&id, None).await? else {
            return Err(missing());
        };
        let ns = file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if !context.can_read(ns) {
            return Err(missing());
        }
        if !locator_contained(&file.locator) {
            return Err(Fault::not_found(
                "memory resolves outside the data directory",
            ));
        }
        if !is_current(&file.frontmatter, (self.clock.wall_ms)()) {
            return Err(missing());
        }
        Ok(file)
    }

    pub async fn forget(
        &self,
        context: &AccessContext<'_>,
        raw_id: &JsonValue,
    ) -> Result<(), Fault> {
        let file = self.get(context, raw_id).await?;
        let namespace = file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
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
        let changed = self.storage.update_memory(&id, &patch, &[]).await?;
        let ns = file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        self.reindex(ns).await;
        if let Some(changed) = changed {
            crate::janitor::queue::enqueue_dirty(&self.data_dir, ns, &[changed]).await;
        }
        Ok(())
    }

    pub async fn health(&self) -> JsonValue {
        JsonValue::Object(vec![("ok".to_owned(), JsonValue::Bool(true))])
    }

    pub async fn list_namespaces(&self, context: &AccessContext<'_>) -> Result<Vec<String>, Fault> {
        Ok(context.read_namespaces.to_vec())
    }

    pub async fn import_status(
        &self,
        context: &AccessContext<'_>,
        raw_id: &JsonValue,
    ) -> Result<ImportJob, Fault> {
        let JsonValue::String(id) = raw_id else {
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
        raw_namespace: &JsonValue,
    ) -> Result<Vec<DocumentView>, Fault> {
        if !context.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "documents is not authorized",
            ));
        }
        require_text("namespace", raw_namespace)?;
        let ns = text_of(raw_namespace);
        if !context.can_read(&ns) {
            return Err(Fault::not_found(format!("no such namespace: {ns}")));
        }
        list_documents(&self.data_dir, &*self.storage, &ns)
            .await
            .map_err(Fault::internal)
    }

    pub fn import_sources(&self, context: &AccessContext<'_>) -> Result<Vec<&'static str>, Fault> {
        if !context.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "import_sources is not authorized",
            ));
        }
        Ok(IMPORT_SOURCE_KINDS.to_vec())
    }

    pub async fn list_janitor_runs(
        &self,
        context: &AccessContext<'_>,
        namespace: Option<&str>,
        limit: Option<f64>,
        all: bool,
    ) -> Result<Vec<LedgerEntry>, Fault> {
        if !context.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "janitor is not authorized",
            ));
        }
        let limit = if all {
            usize::MAX
        } else {
            clamp(limit, 1.0, 500.0, 50.0) as usize
        };
        Ok(list_runs(&self.data_dir, namespace, limit, |ns| {
            context.capabilities.maintain && context.can_write(ns)
        })
        .await?)
    }

    pub async fn get_janitor_run(
        &self,
        context: &AccessContext<'_>,
        run_id: &JsonValue,
    ) -> Result<RunView, Fault> {
        if !context.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "janitor is not authorized",
            ));
        }
        require_text("runId", run_id)?;
        let id = text_of(run_id);
        let view = view_run(&self.data_dir, &id).await?;
        if !context.capabilities.maintain || !context.can_write(&view.entry.namespace) {
            return Err(Fault::service(
                ServiceCode::NotFound,
                format!("no such janitor run: {id}"),
            ));
        }
        Ok(view)
    }
}
