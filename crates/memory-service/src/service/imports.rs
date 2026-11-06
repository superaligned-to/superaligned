use std::path::PathBuf;
use std::sync::Arc;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::types::MemoryFile;
use memory_store::port::StorageLike;

use crate::chunk::Chunk;
use crate::embeddings::Embeddings;
use crate::extraction::ExtractedFact;
use crate::fault::{Fault, ServiceCode};
use crate::import::{
    BoxFut, ChunkPersisted, ImportDeps, extract_via_model, normalise_slug, persist_via_facts,
    retire_memory,
};
use crate::import_admin::{DocumentSource, ImportJobStart};
use crate::import_sources::{
    ImportSource, ImportSourceCode, ImportSourceError, ImportSourceKind, fetch_url_source,
    parse_import_source, read_path_source,
};
use crate::llm::LlmClient;
use crate::persist::{PersistDeps, VectorIndex};
use crate::sanitize::{NeverStoreRule, screen_content};

use super::policy::IngestPolicy;

use super::vectors::read_set_vectors;
use super::write::tag_of;
use super::{Clock, MemoryService};

#[derive(Clone, Debug)]
pub struct StartImport {
    pub body: JsonValue,
    pub agent: Option<crate::agent_identity::AgentIdentity>,
}

struct JobDeps<S: StorageLike + 'static> {
    storage: Arc<S>,
    client: Arc<LlmClient>,
    embeddings: Option<Arc<dyn Embeddings>>,
    data_dir: PathBuf,
    clock: Clock,
    namespace: String,
    namespaces: Vec<String>,
    agent: Option<String>,
    slug: String,
    never_store: Vec<NeverStoreRule>,
    threshold: f64,
    judge: bool,
}

impl<S: StorageLike + 'static> ImportDeps for JobDeps<S> {
    fn read_memories<'a>(&'a self, ns: &'a str) -> BoxFut<'a, Result<Vec<MemoryFile>, String>> {
        Box::pin(async move {
            self.storage
                .read_all_memories(Some(ns))
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn retire<'a>(&'a self, id: &'a str, at: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            retire_memory(&*self.storage, id, at).await?;
            if let Some(file) = self
                .storage
                .get_memory_by_id(id, Some(&self.namespace))
                .await
                .map_err(|e| e.to_string())?
            {
                crate::janitor::queue::enqueue_dirty(&self.data_dir, &self.namespace, &[file])
                    .await;
            }
            Ok(())
        })
    }

    fn extract<'a>(&'a self, chunk: &'a Chunk) -> BoxFut<'a, Result<Vec<ExtractedFact>, String>> {
        Box::pin(async move { extract_via_model(&self.client, &(self.clock.now)(), chunk).await })
    }

    fn persist<'a>(
        &'a self,
        facts: &'a [ExtractedFact],
        chunk: &'a Chunk,
    ) -> BoxFut<'a, Result<ChunkPersisted, String>> {
        Box::pin(async move {
            let wiring = match self.embeddings.as_deref() {
                None => None,
                Some(emb) => Some(read_set_vectors(
                    &self.data_dir,
                    &self.namespace,
                    &self.namespaces,
                    emb,
                )?),
            };
            let now = || (self.clock.now)();
            let result = persist_via_facts(
                &PersistDeps {
                    storage: &*self.storage,
                    client: &self.client,
                    vectors: wiring.as_ref().map(|v| v as &dyn VectorIndex),
                    embeddings: self.embeddings.as_deref(),
                    never_store: self.never_store.clone(),
                    semantic_dedup_threshold: self.threshold,
                    importance_threshold: None,
                    judge_enabled: Some(self.judge),
                    now: &now,
                },
                &self.namespace,
                &self.namespaces,
                self.agent.as_deref(),
                &self.slug,
                facts,
                chunk,
            )
            .await?;
            let mut files = Vec::new();
            for id in &result.written_ids {
                if let Some(file) = self
                    .storage
                    .get_memory_by_id(id, Some(&self.namespace))
                    .await
                    .map_err(|e| e.to_string())?
                {
                    files.push(file);
                }
            }
            crate::janitor::queue::enqueue_dirty(&self.data_dir, &self.namespace, &files).await;
            Ok(result)
        })
    }

    fn now(&self) -> String {
        (self.clock.now)()
    }
}

fn source_fault(err: ImportSourceError) -> Fault {
    let code = match err.code {
        ImportSourceCode::BadRequest => ServiceCode::BadRequest,
        ImportSourceCode::TooLarge => ServiceCode::TooLarge,
    };
    Fault::service(code, err.msg)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn start_import(
        &self,
        context: &AccessContext<'_>,
        req: &StartImport,
    ) -> Result<String, Fault> {
        let slug = normalise_slug(req.body.get("slug").unwrap_or(&JsonValue::Null))
            .map_err(|e| Fault::internal(e.0))?;
        let source = parse_import_source(&req.body).map_err(source_fault)?;
        if source.kind != ImportSourceKind::Text {
            let kind = match source.kind {
                ImportSourceKind::Path => "path",
                _ => "url",
            };
            if !context.capabilities.admin {
                return Err(Fault::service(
                    ServiceCode::Forbidden,
                    format!("import.{kind} is not authorized"),
                ));
            }
        }
        let policy = self.ingest_policy().await?;
        let text = self.load_import_source(&source, &policy).await?;
        let title = match req.body.get("title") {
            Some(JsonValue::String(t)) if !js_trim(t).is_empty() => t.clone(),
            _ => slug.clone(),
        };
        let max_chunks = req
            .body
            .get("maxChunks")
            .and_then(JsonValue::as_f64)
            .map(|n| n as usize);
        let doc_source = DocumentSource {
            kind: source.kind,
            value: match source.kind {
                ImportSourceKind::Text => None,
                _ => Some(source.val.clone()),
            },
        };
        let deps = self.job_deps(context, &slug, &policy, req);
        let id = self.imports.start(ImportJobStart {
            namespace: context.write_namespace.to_owned(),
            slug,
            title,
            source: doc_source,
            text,
            max_chunks,
            deps: Arc::new(deps),
            after: Box::new(|_ns| Box::pin(async { Ok(()) })),
        });
        Ok(id)
    }

    fn job_deps(
        &self,
        context: &AccessContext<'_>,
        slug: &str,
        policy: &IngestPolicy,
        req: &StartImport,
    ) -> JobDeps<S> {
        JobDeps {
            storage: self.storage.clone(),
            client: self.client.clone(),
            embeddings: self.embeddings.clone(),
            data_dir: self.data_dir.clone(),
            clock: self.clock.clone(),
            namespace: context.write_namespace.to_owned(),
            namespaces: context.read_namespaces.to_vec(),
            agent: tag_of(context.write_namespace, req.agent.as_ref()),
            slug: slug.to_owned(),
            never_store: policy.never_store.clone(),
            threshold: policy.semantic_dedup_threshold,
            judge: policy.judge_enabled,
        }
    }

    async fn load_import_source(
        &self,
        source: &ImportSource,
        policy: &IngestPolicy,
    ) -> Result<String, Fault> {
        if source.kind == ImportSourceKind::Text {
            return Ok(source.val.clone());
        }
        let text = match source.kind {
            ImportSourceKind::Path => read_path_source(&source.val, &self.data_dir)
                .await
                .map_err(source_fault)?,
            _ => {
                let opts = self.import_fetch.as_ref();
                match opts {
                    Some(opts) => fetch_url_source(&source.val, opts).await,
                    None => fetch_url_source(&source.val, &Default::default()).await,
                }
                .map_err(source_fault)?
            }
        };
        let screen = screen_content(&text, &policy.never_store);
        if !screen.store {
            return Err(Fault::bad_request(format!(
                "document refused: {}",
                screen.reason.unwrap_or_else(|| "screened".to_owned())
            )));
        }
        Ok(text)
    }
}
