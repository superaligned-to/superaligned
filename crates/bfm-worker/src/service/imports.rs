use std::path::PathBuf;
use std::sync::Arc;

use bfm_core::access::AccessContext;
use bfm_core::entity_alias::AliasBook;
use bfm_core::types::MemoryFile;
use bfm_core::vocab::Vocabulary;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::agent::extract::lookup::{Lookup, Snapshot};
use crate::agent::extract::run::ToolOptions;
use crate::agent::extract::vocab::Vocab;
use crate::chunk::Chunk;
use crate::extraction::ExtractedFact;
use crate::import::{
    BoxFut, ChunkPersisted, ImportDeps, extract_chunk, normalise_slug, persist_via_facts,
    retire_memory,
};
use crate::import_admin::{
    DocumentSource, DocumentView, ImportJob, ImportJobStart, list_documents,
};
use crate::import_sources::{
    ImportSource, ImportSourceCode, ImportSourceError, ImportSourceKind, fetch_url_source,
    parse_import_source, read_path_source,
};
use crate::llm::LlmClient;
use bfm_service::embeddings::Embeddings;
use bfm_service::entity_alias::{
    commit_alias_book, read_alias_log, read_alias_table_for_namespaces,
};
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::persist::{Judge, PersistDeps, VectorIndex};

use crate::judge::LlmJudge;
use bfm_service::sanitize::{NeverStoreRule, screen_content};

use bfm_service::profile::compile;
use bfm_service::service::{IngestPolicy, vocabulary_for};

use super::Worker;
use bfm_service::service::Clock;
use bfm_service::service::read_set_vectors;
use bfm_service::service::tag_of;

#[derive(Clone, Debug)]
pub struct StartImport {
    pub body: Value,
    pub agent: Option<bfm_service::agent_identity::AgentIdentity>,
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
    vocab: Arc<Vocab>,
    guidance: Option<String>,
    engine: Arc<Vocabulary>,
    default_vocab: Arc<Vocabulary>,
    judge_fragment: Option<String>,
    timeout_ms: u64,
    lookup: tokio::sync::OnceCell<Arc<Snapshot>>,
    book: std::sync::Mutex<Option<AliasBook>>,
}

impl<S: StorageLike + 'static> JobDeps<S> {
    async fn lookup(&self) -> Result<Arc<dyn Lookup>, String> {
        let snap = self
            .lookup
            .get_or_try_init(|| async {
                let table = read_alias_table_for_namespaces(&self.data_dir, &self.namespaces)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut files: Vec<MemoryFile> = Vec::new();

                for ns in &self.namespaces {
                    files.extend(
                        self.storage
                            .read_all_memories(Some(ns))
                            .await
                            .map_err(|e| e.to_string())?,
                    );
                }

                Ok::<_, String>(Arc::new(Snapshot::build(
                    &files,
                    table,
                    (self.clock.wall_ms)(),
                    &self.namespace,
                    &self.default_vocab,
                )))
            })
            .await?;

        Ok(Arc::clone(snap) as Arc<dyn Lookup>)
    }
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
            Ok(())
        })
    }

    fn extract<'a>(&'a self, chunk: &'a Chunk) -> BoxFut<'a, Result<Vec<ExtractedFact>, String>> {
        Box::pin(async move {
            let lookup = self.lookup().await?;
            let aliases = read_alias_log(&self.data_dir, &self.namespace)
                .await
                .map_err(|e| e.to_string())?;
            let done = extract_chunk(
                &self.client,
                chunk,
                ToolOptions {
                    guidance: self.guidance.clone(),
                    vocab: Arc::clone(&self.vocab),
                    lookup,
                    aliases,
                    batch: format!("import:{}:{}", self.slug, chunk.index),
                    at: (self.clock.now)(),
                    timeout_ms: self.timeout_ms,
                    limits: None,
                },
            )
            .await?;

            if let Ok(mut held) = self.book.lock() {
                *held = Some(done.book);
            }

            Ok(done.output.facts)
        })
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
            let judge = self.judge.then(|| LlmJudge(&self.client));
            let result = persist_via_facts(
                &PersistDeps {
                    vocab: &self.engine,
                    judge_fragment: self.judge_fragment.as_deref(),
                    storage: &*self.storage,
                    vectors: wiring.as_ref().map(|v| v as &dyn VectorIndex),
                    embeddings: self.embeddings.as_deref(),
                    never_store: self.never_store.clone(),
                    semantic_dedup_threshold: self.threshold,
                    importance_threshold: None,
                    judge: judge.as_ref().map(|j| j as &dyn Judge),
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
            let held = self.book.lock().ok().and_then(|mut g| g.take());

            if let Some(book) = held {
                commit_alias_book(&self.data_dir, &self.namespace, &book)
                    .await
                    .map_err(|e| e.to_string())?;
            }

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

impl<S: StorageLike + 'static> Worker<S> {
    pub fn import_status(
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
        list_documents(self.data_dir(), self.storage(), context.write_namespace)
            .await
            .map_err(Fault::internal)
    }

    pub async fn start_import(
        &self,
        context: &AccessContext<'_>,
        req: &StartImport,
    ) -> Result<String, Fault> {
        let slug = normalise_slug(req.body.get("slug").unwrap_or(&Value::Null))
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
        let policy = self.ingest_policy()?;
        let text = self.load_import_source(&source, &policy).await?;
        let title = match req.body.get("title") {
            Some(Value::String(t)) if !t.trim().is_empty() => t.clone(),
            _ => slug.clone(),
        };
        let max_chunks = req
            .body
            .get("maxChunks")
            .and_then(Value::as_f64)
            .map(|n| n as usize);
        let doc_source = DocumentSource {
            kind: source.kind,
            value: match source.kind {
                ImportSourceKind::Text => None,
                _ => Some(source.val.clone()),
            },
        };
        let deps = self.job_deps(context, &slug, &policy, req)?;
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
    ) -> Result<JobDeps<S>, Fault> {
        let vocabulary = vocabulary_for(self.cfg()).map_err(Fault::internal)?;

        Ok(JobDeps {
            storage: self.storage_arc(),
            client: self.client.clone(),
            embeddings: self.embeddings_arc(),
            data_dir: self.data_dir().to_path_buf(),
            clock: self.clock().clone(),
            namespace: context.write_namespace.to_owned(),
            namespaces: context.read_namespaces.to_vec(),
            agent: tag_of(req.agent.as_ref()),
            slug: slug.to_owned(),
            never_store: policy.never_store.clone(),
            threshold: policy.semantic_dedup_threshold,
            judge: policy.judge_enabled,
            vocab: Arc::new(Vocab::new(&vocabulary)),
            guidance: policy.guidance.clone(),
            engine: Arc::new(compile(&vocabulary).map_err(Fault::internal)?),
            default_vocab: Arc::new(self.vocab().clone()),
            judge_fragment: vocabulary.instructions.judge.clone(),
            timeout_ms: u64::from(self.cfg().llm_timeout_ms),
            lookup: tokio::sync::OnceCell::new(),
            book: std::sync::Mutex::new(None),
        })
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
            ImportSourceKind::Path => read_path_source(&source.val, self.data_dir())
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
