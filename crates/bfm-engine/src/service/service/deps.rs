//! The service's dependencies and the `MemoryService` they open.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::core::access::{GraphName, Need, Permit};
use crate::core::ontology::{CompiledOntology, GraphOntology};
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use crate::store::schema::DEFAULT_GRAPH;

use super::clock::Clock;
use super::communities::CommunityRuntime;
use super::{Eff, SEMANTIC_DEDUP_THRESHOLD, WritePolicy, projection, recorder};
use crate::service::config::Config;
use crate::service::embeddings::Embeddings;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::ontology::default_ontology;

pub(crate) type SharedOntologyCache = Arc<RwLock<HashMap<(String, i64), Arc<CompiledOntology>>>>;

pub struct ServiceDeps<S: StorageLike + 'static> {
    pub cfg: Config,
    pub storage: Arc<S>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub clock: Clock,
    pub ontology: Option<(Arc<CompiledOntology>, GraphOntology)>,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
}

impl<S: StorageLike + 'static> ServiceDeps<S> {
    #[must_use]
    pub fn new(cfg: Config, storage: Arc<S>) -> Self {
        Self {
            cfg,
            storage,
            embeddings: None,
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
            storage: Arc::clone(&self.storage),
            embeddings: self.embeddings.clone(),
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
    pub(crate) settings: Eff,
    pub(crate) clock: Clock,
    pub(crate) vocab: Arc<Vocabulary>,
    pub(crate) ontology: Arc<CompiledOntology>,
    pub(crate) ontology_binding: GraphOntology,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
    pub(crate) projections: Arc<projection::Projections>,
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
        let (ontology, ontology_binding) = deps
            .ontology
            .unwrap_or_else(|| (Arc::new(default_ontology().clone()), GraphOntology::Unset));
        let vocab = Arc::new(ontology.vocab.clone());
        let recorder = recorder::Recorder::spawn(Arc::clone(&deps.storage));
        Ok(Self {
            graph: name,
            data_dir,
            cfg: deps.cfg,
            storage: deps.storage,
            embeddings: deps.embeddings,
            settings,
            clock: deps.clock,
            projections: projection::Projections::new(Arc::clone(&vocab), budget),
            vocab,
            ontology,
            ontology_binding,
            ontology_cache: deps.ontology_cache,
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

    pub fn write_policy(&self) -> WritePolicy {
        WritePolicy {
            semantic_dedup_threshold: SEMANTIC_DEDUP_THRESHOLD,
            vocab: Arc::clone(&self.vocab),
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
            NodeView, Probe,
        };
        use crate::core::access::{Access, Read};

        let dir = temp_dir("memory-wrong-graph-");
        let storage = Arc::new(dir.storage());
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(
            &serde_json::json!({
                "data_dir": dir.path(),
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
    }
}
