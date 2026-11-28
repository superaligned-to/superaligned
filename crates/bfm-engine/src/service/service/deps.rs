//! The service's dependencies and the `MemoryService` they open.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::core::access::{GraphName, Need, Permit};
use crate::core::log;
use crate::core::ontology::{CompiledOntology, GraphOntology};
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use crate::store::schema::DEFAULT_GRAPH;
use serde_json::Value;

use super::clock::Clock;
use super::communities::CommunityRuntime;
use super::{Eff, FeedbackWindows, IngestPolicy, PolicyReader, projection, recorder, sources};
use crate::service::config::Config;
use crate::service::embeddings::Embeddings;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::http::TransportFuture;
use crate::service::ingest_log::{LogEntry, append_log_entry};
use crate::service::profile::{self, Vocabulary as ProfileVocabulary};
use crate::service::sanitize::NeverStoreRule;

pub type LogSink =
    Arc<dyn Fn(LogEntry) -> TransportFuture<'static, Result<(), String>> + Send + Sync>;

pub(crate) type SharedOntologyCache = Arc<RwLock<HashMap<(String, i64), Arc<CompiledOntology>>>>;

pub struct ServiceDeps<S: StorageLike + 'static> {
    pub cfg: Config,
    pub profile_dir: Option<PathBuf>,
    pub storage: Arc<S>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub never_store: Vec<NeverStoreRule>,
    pub log: Option<LogSink>,
    pub clock: Clock,
    pub ontology: Option<(Arc<CompiledOntology>, GraphOntology)>,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
}

impl<S: StorageLike + 'static> ServiceDeps<S> {
    #[must_use]
    pub fn new(cfg: Config, storage: Arc<S>) -> Self {
        Self {
            cfg,
            profile_dir: None,
            storage,
            embeddings: None,
            never_store: Vec::new(),
            log: None,
            clock: Clock::system(),
            ontology: None,
            ontology_cache: None,
        }
    }
}

impl<S: StorageLike + 'static> Clone for ServiceDeps<S> {
    fn clone(&self) -> Self {
        Self {
            cfg: self.cfg.clone(),
            profile_dir: self.profile_dir.clone(),
            storage: Arc::clone(&self.storage),
            embeddings: self.embeddings.clone(),
            never_store: self.never_store.clone(),
            log: self.log.clone(),
            clock: self.clock.clone(),
            ontology: self
                .ontology
                .as_ref()
                .map(|(compiled, binding)| (Arc::clone(compiled), binding.clone())),
            ontology_cache: self.ontology_cache.as_ref().map(Arc::clone),
        }
    }
}

pub struct MemoryService<S: StorageLike + 'static> {
    graph: GraphName,
    pub(crate) cfg: Config,
    pub(crate) data_dir: PathBuf,
    pub(crate) storage: Arc<S>,
    pub(crate) embeddings: Option<Arc<dyn Embeddings>>,
    pub(crate) sink: LogSink,
    pub(crate) settings: Eff,
    pub(crate) policy: PolicyReader,
    pub(crate) clock: Clock,
    pub(crate) feedback: FeedbackWindows,
    pub(crate) vocab: Arc<Vocabulary>,
    pub(crate) ontology: Arc<CompiledOntology>,
    pub(crate) ontology_binding: GraphOntology,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
    profile: ProfileVocabulary,
    pub(crate) projections: Arc<projection::Projections>,
    pub(crate) sources: sources::SourceStore,
    pub(crate) recorder: recorder::Recorder,
    pub(crate) communities: Arc<CommunityRuntime>,
    pub(crate) warming: std::sync::atomic::AtomicBool,
    instance_id: u64,
}

static NEXT_INSTANCE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl<S: StorageLike + 'static> MemoryService<S> {
    pub fn open(deps: ServiceDeps<S>) -> Result<Self, Fault> {
        let budget = projection::Budget::megabytes(deps.cfg.projection_memory_mb);
        Self::open_in(deps, DEFAULT_GRAPH, Arc::new(budget))
    }

    pub(crate) fn open_in(
        deps: ServiceDeps<S>,
        graph: &str,
        budget: Arc<projection::Budget>,
    ) -> Result<Self, Fault> {
        let name = GraphName::parse(graph)
            .ok_or_else(|| Fault::bad_request(format!("{graph} is not a graph name")))?;
        let settings = Eff(crate::service::config::effective(&deps.cfg));
        let data_dir = PathBuf::from(&deps.cfg.data_dir);
        let sink: LogSink = match deps.log {
            Some(sink) => sink,
            None => {
                let dir = data_dir.clone();
                Arc::new(move |entry: LogEntry| {
                    let dir = dir.clone();
                    Box::pin(async move {
                        append_log_entry(&dir, &entry).await;
                        Ok(())
                    })
                })
            }
        };
        let (profile, profile_vocab) =
            profile::load_configured(&deps.cfg, deps.profile_dir.as_deref())
                .map_err(Fault::internal)?;
        let (ontology, ontology_binding, vocab) = match deps.ontology {
            Some((compiled, binding)) => {
                let vocab = Arc::new(compiled.vocab.clone());
                (compiled, binding, vocab)
            }
            None => {
                let compiled = Arc::new(CompiledOntology::from_vocab(profile_vocab.clone()));
                (compiled, GraphOntology::Unset, Arc::new(profile_vocab))
            }
        };
        let recorder = recorder::Recorder::spawn(Arc::clone(&deps.storage), data_dir.clone());
        Ok(Self {
            graph: name,
            data_dir,
            cfg: deps.cfg,
            storage: deps.storage,
            embeddings: deps.embeddings,
            sink,
            settings,
            policy: PolicyReader::new(
                deps.never_store,
                Arc::clone(&vocab),
                profile.instructions.judge.clone(),
            ),
            clock: deps.clock,
            feedback: FeedbackWindows::new(),
            projections: projection::Projections::new(graph, Arc::clone(&vocab), budget),
            vocab,
            ontology,
            ontology_binding,
            ontology_cache: deps.ontology_cache,
            profile,
            sources: sources::SourceStore::default(),
            recorder,
            communities: Arc::new(CommunityRuntime::new()),
            warming: std::sync::atomic::AtomicBool::new(false),
            instance_id: NEXT_INSTANCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        })
    }

    /// Unique identifier for this service instance across its lifetime.
    #[must_use]
    pub fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// Waits for recall records queued so far to land, up to `deadline`.
    pub async fn drain_records(&self, deadline: std::time::Duration) -> bool {
        self.recorder.drain(deadline).await
    }

    /// The graph this service is bound to.
    #[must_use]
    pub fn graph(&self) -> &GraphName {
        &self.graph
    }

    pub(crate) fn check_graph<N: Need>(&self, permit: Permit<'_, N>) -> Result<(), Fault> {
        if permit.graph() != self.graph() {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                format!(
                    "permit is for graph {}, not {}",
                    permit.graph(),
                    self.graph()
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn invalidate_ontology_cache(&self) {
        if let Some(cache) = &self.ontology_cache {
            let graph = self.graph.as_str();
            cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|(g, _), _| g != graph);
        }
    }

    #[must_use]
    pub fn settings(&self) -> &Eff {
        &self.settings
    }

    #[must_use]
    pub fn vocab(&self) -> &Vocabulary {
        &self.vocab
    }

    #[must_use]
    pub fn compiled_ontology(&self) -> &CompiledOntology {
        &self.ontology
    }

    #[must_use]
    pub fn ontology_binding(&self) -> &GraphOntology {
        &self.ontology_binding
    }

    #[must_use]
    pub fn profile(&self) -> &ProfileVocabulary {
        &self.profile
    }

    #[must_use]
    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    #[must_use]
    pub fn storage(&self) -> &S {
        &self.storage
    }

    #[must_use]
    pub fn storage_arc(&self) -> Arc<S> {
        Arc::clone(&self.storage)
    }

    #[must_use]
    pub fn embeddings(&self) -> Option<&dyn Embeddings> {
        self.embeddings.as_deref()
    }

    #[must_use]
    pub fn embeddings_arc(&self) -> Option<Arc<dyn Embeddings>> {
        self.embeddings.clone()
    }

    #[must_use]
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn now(&self) -> String {
        (self.clock.now)()
    }

    pub fn now_ms(&self) -> i64 {
        (self.clock.wall_ms)() as i64
    }

    pub fn ingest_policy(&self) -> Result<IngestPolicy, Fault> {
        let eff = &self.settings;
        self.policy.read(eff).map_err(Fault::internal)
    }

    pub async fn log_entry(&self, entry: LogEntry) {
        let stage = entry.stage.clone();
        if let Err(reason) = (self.sink)(entry).await {
            log::warn(
                "service",
                "ingest log entry dropped",
                &[
                    ("stage", Value::String(stage.to_string())),
                    ("reason", Value::String(reason.to_string())),
                ],
            );
        }
    }

    pub fn reindex(&self, namespace: &str) {
        self.projections.spawn_refresh(
            self.storage.clone(),
            self.data_dir.clone(),
            namespace.to_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::compat::Env;
    use crate::service::config::parse_config;
    use crate::service::test_support::temp_dir;
    use crate::store::port::StorageLike;

    #[tokio::test]
    async fn instance_ids_are_strictly_unique_even_across_drops() {
        let dir = temp_dir("memory-instance-id-");
        let storage = Arc::new(dir.storage());
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &serde_json::json!({
                "data_dir": dir.path(),
                "storage_driver": "postgres",
                "database_url": dir.database_url(),
                "embedding_driver": "none",
            }),
            &Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let id1 = {
            let svc = MemoryService::open(ServiceDeps::new(cfg.clone(), Arc::clone(&storage)))
                .unwrap_or_else(|e| panic!("{e}"));
            svc.instance_id()
        };
        let id2 = MemoryService::open(ServiceDeps::new(cfg, storage))
            .unwrap_or_else(|e| panic!("{e}"))
            .instance_id();
        assert_ne!(id1, id2);
        assert!(id2 > id1);
    }

    #[tokio::test]
    async fn new_service_methods_refuse_wrong_graph_permit() {
        use super::super::{
            GraphPageRankRequest, GraphPathRequest, GraphTraverseRequest, HybridQuery, NodeQuery,
            NodeView, Probe, ProvenanceSearchRequest, RecordTurnInput,
        };
        use crate::core::access::{Access, Read, Write};

        let dir = temp_dir("memory-wrong-graph-");
        let storage = Arc::new(dir.storage());
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &serde_json::json!({
                "data_dir": dir.path(),
                "storage_driver": "postgres",
                "database_url": dir.database_url(),
                "embedding_driver": "none",
            }),
            &Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let svc =
            MemoryService::open(ServiceDeps::new(cfg, storage)).unwrap_or_else(|e| panic!("{e}"));

        let access = Access::full("embedded");
        let other = GraphName::parse("other").unwrap_or_else(|| panic!("valid graph name"));
        let wrong_read =
            || -> Permit<'_, Read> { access.permit(&other).unwrap_or_else(|e| panic!("{e}")) };
        let wrong_write =
            || -> Permit<'_, Write> { access.permit(&other).unwrap_or_else(|e| panic!("{e}")) };
        let assert_forbidden = |label: &str, res: Result<(), Fault>| {
            let Err(err) = res else {
                panic!("{label}: expected forbidden error");
            };
            assert!(
                matches!(err, Fault::Service(ref e) if e.code == ServiceCode::Forbidden),
                "{label}: {err}"
            );
        };

        assert_forbidden(
            "search_lexical",
            svc.search_lexical(wrong_read(), NodeView::default(), "q", 5, None, None)
                .await
                .map(|_| ()),
        );
        assert_forbidden(
            "search_vector",
            svc.search_vector(
                wrong_read(),
                NodeView::default(),
                Probe::Text("q"),
                5,
                None,
                tokio::time::Instant::now(),
            )
            .await
            .map(|_| ()),
        );
        assert_forbidden(
            "search_hybrid",
            svc.search_hybrid(
                wrong_read(),
                NodeView::default(),
                HybridQuery {
                    text: "q",
                    probe: Probe::Text("q"),
                    lexical_weight: 0.5,
                    vector_weight: 0.5,
                    community: None,
                },
                5,
                tokio::time::Instant::now(),
            )
            .await
            .map(|_| ()),
        );
        assert_forbidden(
            "query_nodes",
            svc.query_nodes(
                wrong_read(),
                NodeView::default(),
                &NodeQuery {
                    kind: None,
                    conditions: vec![],
                    order_by: None,
                    limit: 5,
                    community: None,
                },
                None,
            )
            .await
            .map(|_| ()),
        );
        assert_forbidden(
            "traverse_graph",
            svc.traverse_graph(wrong_read(), &GraphTraverseRequest::default(), None)
                .await
                .map(|_| ()),
        );
        assert_forbidden(
            "shortest_path_graph",
            svc.shortest_path_graph(wrong_read(), &GraphPathRequest::default(), None)
                .await
                .map(|_| ()),
        );
        assert_forbidden(
            "pagerank_graph",
            svc.pagerank_graph(wrong_read(), &GraphPageRankRequest::default(), None)
                .await
                .map(|_| ()),
        );
        assert_forbidden(
            "bump_recurrence",
            svc.bump_recurrence(wrong_write(), "n1", None)
                .await
                .map(|_| ()),
        );
        assert_forbidden(
            "search_provenance_candidates",
            svc.search_provenance_candidates(
                wrong_read(),
                ProvenanceSearchRequest {
                    query: "q".to_owned(),
                    sessions: None,
                    exclude_ids: vec![],
                    limit: Some(1),
                    as_of: None,
                },
            )
            .await
            .map(|_| ()),
        );
        assert_forbidden(
            "extraction_snapshot",
            svc.extraction_snapshot(wrong_read(), false)
                .await
                .map(|_| ()),
        );
        assert_forbidden("alias_log", svc.alias_log(wrong_read()).await.map(|_| ()));
        assert_forbidden(
            "commit_aliases",
            svc.commit_aliases(wrong_write(), &[]).await.map(|_| ()),
        );
        assert_forbidden(
            "record_source_turn",
            svc.record_source_turn(
                wrong_write(),
                RecordTurnInput {
                    id: "t-1".to_owned(),
                    session_key: "s-1".to_owned(),
                    role: "user".to_owned(),
                    text: "hi".to_owned(),
                    at: None,
                },
            )
            .await
            .map(|_| ()),
        );
        assert_forbidden(
            "get_source_turn",
            svc.get_source_turn(wrong_read(), "t-1").await.map(|_| ()),
        );
        assert_forbidden(
            "list_source_turns",
            svc.list_source_turns(wrong_read(), None, None, None)
                .await
                .map(|_| ()),
        );
    }
}
