use std::path::PathBuf;
use std::sync::Arc;

use bfm_core::access::{Admin, CatalogPermit, Permit, Read, Write};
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

use bfm_service::service::IngestPolicy;

use super::Worker;
use bfm_service::service::Clock;
use bfm_service::service::node_vectors;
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
    actor: bfm_core::access::Actor,
    slug: String,
    never_store: Vec<NeverStoreRule>,
    threshold: f64,
    judge: bool,
    vocab: Arc<Vocab>,
    guidance: Option<String>,
    compiled_vocab: Arc<Vocabulary>,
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
                    &self.compiled_vocab,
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
                Some(emb) => Some(node_vectors(&self.data_dir, emb)?),
            };
            let now = || (self.clock.now)();
            let judge = self.judge.then(|| LlmJudge(&self.client));
            let result = persist_via_facts(
                &PersistDeps {
                    vocab: &self.compiled_vocab,
                    judge_fragment: self.judge_fragment.as_deref(),
                    storage: &*self.storage,
                    vectors: wiring.as_deref().map(|v| v as &dyn VectorIndex),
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
                Some(self.actor.clone()),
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
    pub fn import_status(&self, p: Permit<'_, Read>, raw_id: &Value) -> Result<ImportJob, Fault> {
        let Value::String(id) = raw_id else {
            return Err(Fault::bad_request("jobId must be a string"));
        };
        let missing = || Fault::not_found(format!("no such import: {id}"));
        let job = self.imports.get(id).ok_or_else(missing)?;
        if job.namespace != p.graph().as_str() {
            return Err(missing());
        }
        Ok(job)
    }

    pub async fn list_documents(&self, p: Permit<'_, Read>) -> Result<Vec<DocumentView>, Fault> {
        list_documents(self.data_dir(), self.storage(), p.graph().as_str())
            .await
            .map_err(Fault::internal)
    }

    /// Starts an import into the permit's graph. A source the server reads
    /// from a path or fetches from an address also needs catalog `admin`.
    pub async fn start_import(
        &self,
        p: Permit<'_, Write>,
        admin: Option<CatalogPermit<'_, Admin>>,
        req: &StartImport,
    ) -> Result<String, Fault> {
        let raw_slug = req.body.get("slug");
        let slug =
            normalise_slug(raw_slug.unwrap_or(&Value::Null)).map_err(|e| Fault::internal(e.0))?;
        let source = parse_import_source(&req.body).map_err(source_fault)?;
        if source.kind != ImportSourceKind::Text {
            let kind = match source.kind {
                ImportSourceKind::Path => "path",
                _ => "url",
            };
            if admin.is_none() {
                return Err(Fault::service(
                    ServiceCode::Forbidden,
                    format!("import.{kind} is not authorized: catalog scope admin is required"),
                ));
            }
        }
        let policy = self.ingest_policy()?;
        if let Some(raw) = raw_slug.and_then(Value::as_str) {
            screen_import_field(raw, &policy.never_store)?;
        }
        screen_import_field(&slug, &policy.never_store)?;
        let title = match req.body.get("title") {
            Some(Value::String(t)) if !t.trim().is_empty() => t.clone(),
            _ => slug.clone(),
        };
        screen_import_field(&title, &policy.never_store)?;
        let text = self.load_import_source(&source, &policy).await?;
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
        let namespace = p.graph().as_str();
        let deps = self.job_deps(namespace, p.actor().clone(), &slug, &policy, req);
        let id = self.imports.start(ImportJobStart {
            namespace: namespace.to_owned(),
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
        namespace: &str,
        actor: bfm_core::access::Actor,
        slug: &str,
        policy: &IngestPolicy,
        req: &StartImport,
    ) -> JobDeps<S> {
        JobDeps {
            storage: self.storage_arc(),
            client: self.client.clone(),
            embeddings: self.embeddings_arc(),
            data_dir: self.data_dir().to_path_buf(),
            clock: self.clock().clone(),
            namespace: namespace.to_owned(),
            namespaces: vec![namespace.to_owned()],
            agent: tag_of(req.agent.as_ref()),
            actor,
            slug: slug.to_owned(),
            never_store: policy.never_store.clone(),
            threshold: policy.semantic_dedup_threshold,
            judge: policy.judge_enabled,
            vocab: Arc::new(Vocab::new(self.profile())),
            guidance: policy.guidance.clone(),
            compiled_vocab: Arc::clone(&policy.vocab),
            judge_fragment: policy.judge_fragment.clone(),
            timeout_ms: u64::from(self.cfg().llm_timeout_ms),
            lookup: tokio::sync::OnceCell::new(),
            book: std::sync::Mutex::new(None),
        }
    }

    async fn load_import_source(
        &self,
        source: &ImportSource,
        policy: &IngestPolicy,
    ) -> Result<String, Fault> {
        let text = match source.kind {
            ImportSourceKind::Text => source.val.clone(),
            ImportSourceKind::Path => read_path_source(&source.val, self.data_dir())
                .await
                .map_err(source_fault)?,
            ImportSourceKind::Url => {
                let opts = self.import_fetch.as_ref();
                match opts {
                    Some(opts) => fetch_url_source(&source.val, opts).await,
                    None => fetch_url_source(&source.val, &Default::default()).await,
                }
                .map_err(source_fault)?
            }
        };
        screen_import_field(&text, &policy.never_store)?;
        Ok(text)
    }
}

fn screen_import_field(value: &str, never_store: &[NeverStoreRule]) -> Result<(), Fault> {
    let screen = screen_content(value, never_store);
    if !screen.store {
        return Err(Fault::bad_request(format!(
            "document refused: {}",
            screen.reason.unwrap_or_else(|| "screened".to_owned())
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bfm_core::access::{Access, GraphName, LOCAL};
    use bfm_service::config::parse_config;
    use bfm_service::sanitize::never_store_rule;
    use bfm_service::service::{Clock, MemoryService, ServiceDeps};
    use bfm_store::testing::temp_dir;
    use serde_json::json;

    use super::*;
    use crate::agent::Session;
    use crate::llm::{
        CompletionResult, LlmError, LlmOptions, SessionRequest, Transport, TransportFuture,
        TransportRequest, create_llm_client,
    };

    struct NoopTransport;

    impl Transport for NoopTransport {
        fn complete<'a>(
            &'a self,
            _request: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async { Err(LlmError::message("unused")) })
        }

        fn session<'a>(
            &'a self,
            _request: SessionRequest,
        ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
            Box::pin(async { Err(LlmError::message("unused")) })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_import_screens_text_source_slug_and_title() {
        let dir = temp_dir("bfm-imports-ns-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &json!({"data_dir": dir.path().display().to_string()}),
            &bfm_core::compat::Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
        deps.never_store = vec![
            never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}")),
            never_store_rule("secret_raw_slug").unwrap_or_else(|e| panic!("{e}")),
            never_store_rule("secret-norm-slug").unwrap_or_else(|e| panic!("{e}")),
        ];
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let client = create_llm_client(LlmOptions {
            transport: Arc::new(NoopTransport),
            max_in_flight: 1,
            max_queue: 4,
            models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
        });
        let origins: crate::service::Origins =
            Arc::new(|_| Box::pin(async { Ok(Some(Access::full(LOCAL))) }));
        let worker = Worker::new(
            Arc::new(MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))),
            crate::service::WorkerDeps::new(Arc::new(client), origins),
        );
        let access = Access::full(LOCAL);
        let graph = GraphName::default();

        let cases = [
            (
                "ImportSourceKind::Text",
                json!({"slug": "clean-doc", "text": "Contains TOP_SECRET_ALPHA token"}),
            ),
            (
                "raw slug before normalise_slug",
                json!({"slug": "secret_raw_slug", "text": "clean text"}),
            ),
            (
                "normalised slug",
                json!({"slug": "SECRET_NORM_SLUG", "text": "clean text"}),
            ),
            (
                "title",
                json!({"slug": "clean-doc", "title": "My TOP_SECRET_ALPHA Title", "text": "clean text"}),
            ),
        ];

        for (label, body) in cases {
            let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
            let res = worker
                .start_import(p, None, &StartImport { body, agent: None })
                .await;
            assert!(
                res.is_err(),
                "{label}: expected never-store refusal, got {res:?}"
            );
        }
    }
}
