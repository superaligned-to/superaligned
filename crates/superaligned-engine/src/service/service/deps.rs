use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::core::access::{GraphName, Need, Permit};
use crate::core::ontology::{CompiledOntology, GraphOntology};
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use crate::store::schema::DEFAULT_GRAPH;

use super::clock::Clock;
use super::{WritePolicy, projection, recorder};
use crate::service::config::{Config, LearningConfig};
use crate::service::embeddings::EmbeddingRuntime;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::ontology::default_ontology;

pub(crate) type SharedOntologyCache = Arc<RwLock<HashMap<(String, i64), Arc<CompiledOntology>>>>;

pub struct ServiceDeps<S: StorageLike + 'static> {
    pub cfg: Config,
    pub storage: Arc<S>,
    pub clock: Clock,
    pub ontology: Option<(Arc<CompiledOntology>, GraphOntology)>,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
    pub(crate) embeddings: Option<Arc<EmbeddingRuntime>>,
}

impl<S: StorageLike + 'static> ServiceDeps<S> {
    #[must_use]
    pub fn new(cfg: Config, storage: Arc<S>) -> Self {
        Self {
            cfg,
            storage,
            clock: Clock::system(),
            ontology: None,
            ontology_cache: None,
            embeddings: None,
        }
    }
}

impl<S: StorageLike + 'static> Clone for ServiceDeps<S> {
    fn clone(&self) -> Self {
        Self {
            cfg: self.cfg.clone(),
            storage: Arc::clone(&self.storage),
            clock: self.clock.clone(),
            ontology: self
                .ontology
                .as_ref()
                .map(|(compiled, binding)| (Arc::clone(compiled), binding.clone())),
            ontology_cache: self.ontology_cache.as_ref().map(Arc::clone),
            embeddings: self.embeddings.as_ref().map(Arc::clone),
        }
    }
}

pub struct MemoryService<S: StorageLike + 'static> {
    graph: GraphName,
    pub(crate) storage: Arc<S>,
    pub(crate) clock: Clock,
    pub(crate) vocab: Arc<Vocabulary>,
    pub(crate) ontology: Arc<CompiledOntology>,
    pub(crate) ontology_binding: GraphOntology,
    pub(crate) ontology_cache: Option<SharedOntologyCache>,
    pub(crate) projections: Arc<projection::Projections>,
    pub(crate) node_bm25: std::sync::Mutex<Option<Arc<super::search::CachedNodeBm25>>>,
    pub(crate) recorder: recorder::Recorder,
    pub(crate) embeddings: Arc<EmbeddingRuntime>,
    pub(crate) learning: LearningConfig,
}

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
        let (ontology, ontology_binding) = deps
            .ontology
            .unwrap_or_else(|| (Arc::new(default_ontology().clone()), GraphOntology::Unset));
        let vocab = Arc::new(ontology.vocab.clone());
        let recorder = recorder::Recorder::spawn(Arc::clone(&deps.storage));
        let embeddings = deps
            .embeddings
            .unwrap_or_else(|| Arc::new(EmbeddingRuntime::new(deps.cfg.embeddings.clone())));
        let learning = deps.cfg.learning.clone();
        Ok(Self {
            graph: name,
            storage: deps.storage,
            clock: deps.clock,
            projections: projection::Projections::new(Arc::clone(&vocab), budget),
            node_bm25: std::sync::Mutex::new(None),
            vocab,
            ontology,
            ontology_binding,
            ontology_cache: deps.ontology_cache,
            recorder,
            embeddings,
            learning,
        })
    }

    pub async fn drain_records(&self, deadline: std::time::Duration) -> bool {
        self.recorder.drain(deadline).await
    }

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
    pub fn vocab(&self) -> &Vocabulary {
        &self.vocab
    }

    #[must_use]
    pub fn storage(&self) -> &S {
        &self.storage
    }

    #[must_use]
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn now(&self) -> String {
        (self.clock.now)()
    }

    pub fn write_policy(&self) -> WritePolicy {
        WritePolicy {
            vocab: Arc::clone(&self.vocab),
        }
    }

    #[must_use]
    pub fn embeddings(&self) -> &Arc<EmbeddingRuntime> {
        &self.embeddings
    }

    #[must_use]
    pub fn learning(&self) -> &LearningConfig {
        &self.learning
    }

    pub fn reindex(&self, namespace: &str) {
        self.projections
            .spawn_refresh(self.storage.clone(), namespace.to_owned());
        self.embeddings.notify_work();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::compat::Env;
    use crate::service::config::parse_config;
    use crate::store::testing::temp_dir;

    #[tokio::test]
    async fn new_service_methods_refuse_wrong_graph_permit() {
        use super::super::{GraphTraverseRequest, NodeQuery, NodeView};
        use crate::core::access::{Access, Read};

        let dir = temp_dir("memory-wrong-graph-");
        let storage = Arc::new(dir.storage());
        let cfg = parse_config(
            &serde_json::json!({
                "database_url": dir.database_url(),
            }),
            &Env::new(),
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
            svc.search_lexical(wrong_read(), NodeView::default(), "q", 5, None)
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
    }
}
