use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::core::access::{
    Access, Actor, CatalogScopes, Grants, GraphName, LOCAL, OntologyAdmin, Permit, Scope, Scopes,
    Write,
};
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{
    CompiledOntology, CreateGraphOntology, GraphOntology, OntologyDocument, OntologyRef,
    compile_ontology,
};
use crate::store::port::StorageLike;
use crate::store::postgres::{DERIVED, Graph, Graphs, PostgresStorage, Standing, detached};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, watch};

use super::batch::ApplyRequest;
use super::projection::Budget;
use super::task_context::TaskContextRegistry;
use super::{MemoryService, ServiceDeps};
use crate::service::embeddings::EmbeddingRuntime;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::ontology::{
    DEFAULT_ONTOLOGY_GRAPH, compile_document, default_document, default_ontology,
    document_to_batch_ops,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OntologyImportOutcome {
    pub graph: String,
    pub revision: i64,
    pub node_types: usize,
    pub edge_types: usize,
}

pub const MAX_OPEN_GRAPHS: usize = 64;
pub const IDLE_GRAPH_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug)]
pub struct OpenLimits {
    pub max: usize,
    pub idle: Duration,
}

impl Default for OpenLimits {
    fn default() -> Self {
        Self {
            max: MAX_OPEN_GRAPHS,
            idle: IDLE_GRAPH_TTL,
        }
    }
}

pub type DeriveHook = Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenTimings {
    pub open_ms: f64,
    pub derive_ms: f64,
}

type OpenOutcome = Result<(Arc<MemoryService<PostgresStorage>>, OpenTimings), Fault>;

struct CachedOntology {
    identity: String,
    revision: i64,
    compiled: Arc<CompiledOntology>,
}

struct Held {
    svc: Arc<MemoryService<PostgresStorage>>,
    standing: Standing,
    used: Instant,
}

struct GraphServicesInner {
    graphs: Arc<Graphs>,
    deps: ServiceDeps<PostgresStorage>,
    budget: Arc<Budget>,
    embeddings: Arc<EmbeddingRuntime>,
    task_context: Arc<TaskContextRegistry>,
    open: std::sync::Mutex<HashMap<String, Held>>,
    gates: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    opening_now: std::sync::Mutex<HashSet<String>>,
    in_flight: std::sync::Mutex<HashMap<String, watch::Receiver<Option<OpenOutcome>>>>,
    ontology_cache: RwLock<HashMap<(String, i64), CachedOntology>>,
    limits: OpenLimits,
    before_derive: Option<DeriveHook>,
}

struct InFlightGuard {
    inner: Arc<GraphServicesInner>,
    name: String,
    active: bool,
}

impl InFlightGuard {
    fn clear(&mut self) {
        if self.active {
            self.active = false;
            self.inner
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.name);
            self.inner
                .opening_now
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.name);
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct GraphServices {
    inner: Arc<GraphServicesInner>,
}

impl GraphServicesInner {
    fn gate(&self, name: &str) -> Arc<Mutex<()>> {
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            gates
                .entry(name.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    async fn compiled_ontology(
        &self,
        ontology_graph: &str,
        revision: i64,
    ) -> Result<Arc<CompiledOntology>, Fault> {
        let key = (ontology_graph.to_owned(), revision);
        let not_found =
            || Fault::not_found(format!("schema graph {ontology_graph} does not exist"));
        let current = async {
            let store = self
                .graphs
                .open_graph(ontology_graph)
                .await?
                .ok_or_else(not_found)?;
            let revision = store.storage().revision().await?;
            Ok::<_, Fault>((store, revision))
        };
        let (standing, current) = tokio::join!(self.graphs.standing(ontology_graph), current);
        let standing = standing?.ok_or_else(not_found)?;
        let (store, current_rev) = current?;
        if let Some(hit) = self
            .ontology_cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .filter(|hit| hit.identity == standing.identity && hit.revision == current_rev)
        {
            return Ok(Arc::clone(&hit.compiled));
        }
        if revision < 0 || revision > current_rev {
            return Err(Fault::bad_request(format!(
                "schema graph {ontology_graph} revision {revision} is out of range (current: {current_rev})"
            )));
        }
        let nodes = store.storage().nodes_at(Some(revision)).await?;
        let edges = store.storage().edges_at(Some(revision)).await?;
        let compiled = Arc::new(
            compile_ontology(&nodes, &edges, Some(ontology_graph), Some(revision))
                .map_err(Fault::bad_request)?,
        );
        self.ontology_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                key,
                CachedOntology {
                    identity: standing.identity,
                    revision: current_rev,
                    compiled: Arc::clone(&compiled),
                },
            );
        Ok(compiled)
    }

    fn held(&self, name: &str) -> Option<(Arc<MemoryService<PostgresStorage>>, Standing)> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let held = open.get_mut(name)?;
        held.used = Instant::now();
        Some((Arc::clone(&held.svc), held.standing.clone()))
    }

    async fn current(
        &self,
        name: &str,
    ) -> Result<Option<Arc<MemoryService<PostgresStorage>>>, Fault> {
        let Some((svc, standing)) = self.held(name) else {
            return Ok(None);
        };
        let compiled = async {
            match &standing.graph.ontology_ref {
                GraphOntology::Pinned(r) => {
                    Some(self.compiled_ontology(&r.graph, r.revision).await)
                }
                _ => None,
            }
        };
        let (now, compiled) = tokio::join!(self.graphs.standing(name), compiled);
        let now = now?;
        if now.as_ref() == Some(&standing) {
            let compiled = compiled.transpose()?;
            if compiled.is_none_or(|compiled| Arc::ptr_eq(&compiled, &svc.ontology)) {
                return Ok(Some(svc));
            }
        }
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        self.graphs.forget(name).await;
        match now {
            Some(_) => Ok(None),
            None => Err(Fault::not_found(format!("graph {name} does not exist"))),
        }
    }

    async fn open_locked(&self, name: &str) -> OpenOutcome {
        if let Some(svc) = self.current(name).await? {
            return Ok((svc, OpenTimings::default()));
        }
        let open_at = Instant::now();
        let standing = self
            .graphs
            .standing(name)
            .await?
            .ok_or_else(|| Fault::not_found(format!("graph {name} does not exist")))?;
        let meta = &standing.graph;
        let mut deps = self.deps.clone();
        deps.embeddings = Some(Arc::clone(&self.embeddings));
        deps.task_context = Some(Arc::clone(&self.task_context));
        let store = self
            .graphs
            .open_graph(name)
            .await?
            .ok_or_else(|| Fault::not_found(format!("graph {name} does not exist")))?;
        deps.storage = Arc::new(store.storage());
        deps.ontology = match &meta.ontology_ref {
            GraphOntology::Unset => None,
            GraphOntology::None => Some((
                Arc::new(CompiledOntology::schemaless()),
                GraphOntology::None,
            )),
            GraphOntology::Metamodel => Some((
                Arc::new(CompiledOntology::metamodel()),
                GraphOntology::Metamodel,
            )),
            GraphOntology::Pinned(r) => {
                let compiled = self.compiled_ontology(&r.graph, r.revision).await?;
                Some((compiled, GraphOntology::Pinned(r.clone())))
            }
        };
        let svc = Arc::new(MemoryService::open_in(
            deps,
            name,
            Arc::clone(&self.budget),
        )?);
        let open_ms = open_at.elapsed().as_secs_f64() * 1000.0;
        let derive_at = Instant::now();
        if let Some(hook) = &self.before_derive {
            hook(name).await;
        }
        let pinned = matches!(meta.ontology_ref, GraphOntology::Pinned(_));
        svc.storage()
            .materialize_with_schema(svc.vocab(), pinned)
            .await?;
        let derive_ms = derive_at.elapsed().as_secs_f64() * 1000.0;
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                name.to_owned(),
                Held {
                    svc: Arc::clone(&svc),
                    standing,
                    used: Instant::now(),
                },
            );
        self.evict_locked().await;
        Ok((svc, OpenTimings { open_ms, derive_ms }))
    }

    async fn evict_locked(&self) -> Vec<String> {
        let evicted = self.pick_evictions(Instant::now());
        for name in &evicted {
            self.graphs.forget(name).await;
        }
        self.gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, gate| Arc::strong_count(gate) > 1);
        evicted
    }

    fn pick_evictions(&self, now: Instant) -> Vec<String> {
        let opening = self
            .opening_now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let mut evicted: Vec<String> = open
            .iter()
            .filter(|(name, held)| {
                !held.standing.graph.is_default
                    && !opening.contains(name.as_str())
                    && now.saturating_duration_since(held.used) >= self.limits.idle
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in &evicted {
            open.remove(name);
        }
        let mut by_age: Vec<(Instant, String)> = open
            .iter()
            .filter(|(name, held)| {
                !held.standing.graph.is_default && !opening.contains(name.as_str())
            })
            .map(|(name, held)| (held.used, name.clone()))
            .collect();
        let excess = open.len().saturating_sub(self.limits.max);
        by_age.sort();
        for (_, name) in by_age.into_iter().take(excess) {
            open.remove(&name);
            evicted.push(name);
        }
        evicted
    }
}

impl GraphServices {
    #[must_use]
    pub fn new(graphs: Arc<Graphs>, deps: ServiceDeps<PostgresStorage>) -> Self {
        Self::with_limits_and_hook(graphs, deps, OpenLimits::default(), None)
    }

    #[must_use]
    pub fn with_limits(
        graphs: Arc<Graphs>,
        deps: ServiceDeps<PostgresStorage>,
        limits: OpenLimits,
    ) -> Self {
        Self::with_limits_and_hook(graphs, deps, limits, None)
    }

    #[must_use]
    pub fn with_limits_and_hook(
        graphs: Arc<Graphs>,
        deps: ServiceDeps<PostgresStorage>,
        limits: OpenLimits,
        before_derive: Option<DeriveHook>,
    ) -> Self {
        let budget = Arc::new(Budget::megabytes(deps.cfg.projection_memory_mb));
        let embeddings = deps
            .embeddings
            .clone()
            .unwrap_or_else(|| Arc::new(EmbeddingRuntime::new(deps.cfg.embeddings.clone())));
        let task_context = deps
            .task_context
            .clone()
            .unwrap_or_else(|| Arc::new(TaskContextRegistry::new()));
        Self {
            inner: Arc::new(GraphServicesInner {
                graphs,
                deps,
                budget,
                embeddings,
                task_context,
                open: std::sync::Mutex::default(),
                gates: std::sync::Mutex::default(),
                opening_now: std::sync::Mutex::default(),
                in_flight: std::sync::Mutex::default(),
                ontology_cache: RwLock::default(),
                limits: OpenLimits {
                    max: limits.max.max(1),
                    idle: limits.idle,
                },
                before_derive,
            }),
        }
    }

    #[must_use]
    pub fn embeddings(&self) -> &Arc<EmbeddingRuntime> {
        &self.inner.embeddings
    }

    #[must_use]
    pub fn task_context(&self) -> &Arc<TaskContextRegistry> {
        &self.inner.task_context
    }

    #[must_use]
    pub fn graphs(&self) -> &Arc<Graphs> {
        &self.inner.graphs
    }

    pub async fn default_graph_name(&self) -> Result<String, Fault> {
        self.inner
            .graphs
            .default_graph_name()
            .await
            .map_err(Fault::from)
    }

    #[must_use]
    pub fn warming_names(&self) -> Vec<String> {
        let set: BTreeSet<String> = self
            .inner
            .opening_now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        set.into_iter().collect()
    }

    #[must_use]
    pub fn held_service(&self, name: &str) -> Option<Arc<MemoryService<PostgresStorage>>> {
        self.inner
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .map(|h| Arc::clone(&h.svc))
    }

    pub async fn compiled_ontology(
        &self,
        ontology_graph: &str,
        revision: i64,
    ) -> Result<Arc<CompiledOntology>, Fault> {
        self.inner.compiled_ontology(ontology_graph, revision).await
    }

    pub async fn create_graph(
        &self,
        name: &str,
        ontology: CreateGraphOntology,
    ) -> Result<Graph, Fault> {
        let binding = self.resolve_create_ontology(ontology).await?;
        self.inner
            .graphs
            .create_graph_with(name, &binding)
            .await
            .map_err(|err| {
                let msg = err.to_string();
                if msg.contains("already exists") {
                    Fault::service(ServiceCode::Conflict, msg)
                } else if msg.contains("Invalid graph name") {
                    Fault::bad_request(msg)
                } else {
                    Fault::from(err)
                }
            })?;
        self.inner
            .graphs
            .get(name)
            .await?
            .ok_or_else(|| Fault::internal(format!("created graph {name} missing from catalog")))
    }

    pub async fn create_ontology_graph(&self, name: &str) -> Result<Graph, Fault> {
        self.create_graph(name, CreateGraphOntology::Metamodel)
            .await
    }

    pub async fn bind_ontology(
        &self,
        graph: &str,
        ontology: CreateGraphOntology,
    ) -> Result<Graph, Fault> {
        if GraphName::parse(graph).is_none() {
            return Err(Fault::bad_request(format!("Invalid graph name: {graph}")));
        }
        if matches!(ontology, CreateGraphOntology::Metamodel) {
            return Err(Fault::bad_request(
                "cannot convert an existing graph into a metamodel schema graph",
            ));
        }
        let gate = self.inner.gate(graph);
        let _one = gate.lock().await;
        let meta = self
            .inner
            .graphs
            .get(graph)
            .await?
            .ok_or_else(|| Fault::not_found(format!("graph {graph} does not exist")))?;
        if meta.ontology_ref.is_metamodel() {
            return Err(Fault::bad_request(format!(
                "graph {graph} is a schema graph and cannot be rebound"
            )));
        }
        let binding = self.resolve_create_ontology(ontology).await?;
        if let GraphOntology::Pinned(ref ont_ref) = binding {
            let compiled = self
                .compiled_ontology(&ont_ref.graph, ont_ref.revision)
                .await?;
            let store = self
                .inner
                .graphs
                .open_graph(graph)
                .await?
                .ok_or_else(|| Fault::not_found(format!("graph {graph} does not exist")))?;
            let storage = store.storage();
            let nodes = storage.nodes_at(None).await?;
            let edges = storage.edges_at(None).await?;
            validate_graph_against_ontology(&nodes, &edges, &compiled)?;
        }
        let updated = self
            .inner
            .graphs
            .set_graph_ontology(graph, &binding)
            .await?;
        if !updated {
            return Err(Fault::not_found(format!("graph {graph} does not exist")));
        }
        self.inner
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(graph);
        self.inner
            .graphs
            .get(graph)
            .await?
            .ok_or_else(|| Fault::not_found(format!("graph {graph} does not exist")))
    }

    pub async fn update_graph(
        &self,
        name: &str,
        new_name: Option<&str>,
        is_default: Option<bool>,
    ) -> Result<Graph, Fault> {
        if GraphName::parse(name).is_none() {
            return Err(Fault::bad_request(format!("Invalid graph name: {name}")));
        }
        if let Some(target) = new_name
            && GraphName::parse(target).is_none()
        {
            return Err(Fault::bad_request(format!("Invalid graph name: {target}")));
        }
        let (first_gate, second_gate) = match new_name {
            Some(target) if target != name => {
                if name < target {
                    (self.inner.gate(name), Some(self.inner.gate(target)))
                } else {
                    (self.inner.gate(target), Some(self.inner.gate(name)))
                }
            }
            _ => (self.inner.gate(name), None),
        };
        let _first = first_gate.lock().await;
        let _second = match &second_gate {
            Some(gate) => Some(gate.lock().await),
            None => None,
        };
        let updated = self
            .inner
            .graphs
            .update_graph(name, new_name, is_default)
            .await
            .map_err(|err| {
                let msg = err.to_string();
                if msg.contains("already exists") {
                    Fault::service(ServiceCode::Conflict, msg)
                } else if msg.contains("Invalid graph name")
                    || msg.contains("cannot unset default graph")
                    || msg.contains("schema graph cannot be set as the default graph")
                {
                    Fault::bad_request(msg)
                } else {
                    Fault::from(err)
                }
            })?
            .ok_or_else(|| Fault::not_found(format!("graph {name} does not exist")))?;

        let renamed = new_name.is_some_and(|target| target != name);
        let moved_default = is_default == Some(true);
        let to_forget: Vec<String> = {
            let mut open = self
                .inner
                .open
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut drop_keys: Vec<String> = Vec::new();
            for (held_name, held) in open.iter() {
                let stale_name = held_name == name || new_name == Some(held_name.as_str());
                let stale_default = moved_default && held.standing.graph.is_default;
                let stale_onto = renamed
                    && matches!(
                        &held.standing.graph.ontology_ref,
                        GraphOntology::Pinned(r) if r.graph == name
                    );
                if stale_name || stale_default || stale_onto {
                    drop_keys.push(held_name.clone());
                }
            }
            for key in &drop_keys {
                open.remove(key);
            }
            drop_keys
        };
        for key in to_forget {
            self.inner.graphs.forget(&key).await;
        }
        if renamed {
            self.inner
                .ontology_cache
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(onto_graph, _), _| onto_graph != name);
        }
        Ok(updated)
    }

    pub async fn drop_graph(&self, name: &str) -> Result<bool, Fault> {
        if crate::core::access::GraphName::parse(name).is_none() {
            return Err(Fault::bad_request(format!("Invalid graph name: {name}")));
        }
        let gate = self.inner.gate(name);
        let _one = gate.lock().await;
        let all = self.inner.graphs.list().await?;
        if let Some(target) = all.iter().find(|g| g.name == name)
            && target.is_default
        {
            return Err(Fault::bad_request("default graph cannot be dropped"));
        }
        let pinned: Vec<String> = all
            .into_iter()
            .filter(|g| {
                g.name != name
                    && matches!(&g.ontology_ref, GraphOntology::Pinned(r) if r.graph == name)
            })
            .map(|g| g.name)
            .collect();
        if !pinned.is_empty() {
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!(
                    "graph {name} is the schema of graphs: {}",
                    pinned.join(", ")
                ),
            ));
        }
        let dropped = self.inner.graphs.drop_graph(name).await.map_err(|err| {
            let msg = err.to_string();
            if msg.contains("default graph cannot be dropped") || msg.contains("Invalid graph name")
            {
                Fault::bad_request(msg)
            } else {
                Fault::from(err)
            }
        })?;
        if dropped {
            self.inner
                .open
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(name);
        }
        Ok(dropped)
    }

    async fn resolve_create_ontology(
        &self,
        ontology: CreateGraphOntology,
    ) -> Result<GraphOntology, Fault> {
        match ontology {
            CreateGraphOntology::None => Ok(GraphOntology::None),
            CreateGraphOntology::Metamodel => Ok(GraphOntology::Metamodel),
            CreateGraphOntology::Ref { graph, revision } => {
                self.pin_ontology_ref(&graph, revision).await
            }
            CreateGraphOntology::Default => {
                self.pin_ontology_ref(DEFAULT_ONTOLOGY_GRAPH, None).await
            }
        }
    }

    async fn pin_ontology_ref(
        &self,
        ontology_graph: &str,
        revision: Option<i64>,
    ) -> Result<GraphOntology, Fault> {
        let meta = self
            .inner
            .graphs
            .get(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("schema graph {ontology_graph} does not exist"))
            })?;
        if !meta.ontology_ref.is_metamodel() {
            return Err(Fault::bad_request(format!(
                "graph {ontology_graph} is not a schema graph"
            )));
        }
        let store = self
            .inner
            .graphs
            .open_graph(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("schema graph {ontology_graph} does not exist"))
            })?;
        let rev = match revision {
            Some(r) => r,
            None => store.storage().revision().await?,
        };
        let _ = self.compiled_ontology(ontology_graph, rev).await?;
        Ok(GraphOntology::Pinned(OntologyRef {
            graph: ontology_graph.to_owned(),
            revision: rev,
        }))
    }

    pub async fn import_ontology(
        &self,
        ontology_graph: &str,
        doc: &OntologyDocument,
        write: Permit<'_, Write>,
    ) -> Result<OntologyImportOutcome, Fault> {
        if write.graph().as_str() != ontology_graph {
            return Err(Fault::bad_request(format!(
                "write permit is for graph {}, not {ontology_graph}",
                write.graph()
            )));
        }
        let meta = self
            .inner
            .graphs
            .get(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("schema graph {ontology_graph} does not exist"))
            })?;
        if !meta.ontology_ref.is_metamodel() {
            return Err(Fault::bad_request(format!(
                "graph {ontology_graph} is not a schema graph"
            )));
        }

        compile_document(doc).map_err(Fault::bad_request)?;
        let svc = self.get(ontology_graph).await?;
        let existing_nodes = svc.storage().nodes_at(None).await?;
        let existing_edges = svc.storage().edges_at(None).await?;
        let ops = document_to_batch_ops(doc, &existing_nodes, &existing_edges);

        if !ops.is_empty() {
            svc.apply_batch(
                Some(write),
                None,
                &ApplyRequest {
                    idempotency_key: None,
                    session_key: Some("ontology-import".to_owned()),
                    agent: None,
                    operations: ops,
                },
            )
            .await?;
        }

        let revision = svc.storage().revision().await?;
        let compiled = self.compiled_ontology(ontology_graph, revision).await?;
        Ok(OntologyImportOutcome {
            graph: ontology_graph.to_owned(),
            revision,
            node_types: compiled.schema.node_types().len(),
            edge_types: compiled.schema.edge_types().len(),
        })
    }

    pub async fn import_ontology_as_admin(
        &self,
        ontology_graph: &str,
        doc: &OntologyDocument,
        admin: Permit<'_, OntologyAdmin>,
    ) -> Result<OntologyImportOutcome, Fault> {
        if admin.graph().as_str() != ontology_graph {
            return Err(Fault::bad_request(format!(
                "schema-admin permit is for graph {}, not {ontology_graph}",
                admin.graph()
            )));
        }
        let access = Access {
            actor: admin.actor().clone(),
            grants: Grants::new(
                Scopes::default(),
                vec![(admin.graph().clone(), Scopes::default().with(Scope::Write))],
            ),
            catalog: CatalogScopes::default(),
            delegate: false,
        };
        let write = access
            .permit::<Write>(admin.graph())
            .map_err(|e| Fault::internal(e.to_string()))?;
        self.import_ontology(ontology_graph, doc, write).await
    }

    pub async fn export_ontology_document(
        &self,
        ontology_graph: &str,
        revision: Option<i64>,
    ) -> Result<OntologyDocument, Fault> {
        let store = self
            .inner
            .graphs
            .open_graph(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("schema graph {ontology_graph} does not exist"))
            })?;
        let rev = match revision {
            Some(r) => r,
            None => store.storage().revision().await?,
        };
        let compiled = self.compiled_ontology(ontology_graph, rev).await?;
        Ok(OntologyDocument::from_schema(
            Some(ontology_graph.to_owned()),
            &compiled.schema,
        ))
    }

    pub async fn ensure_default_ontology(&self) -> Result<GraphOntology, Fault> {
        self.inner
            .deps
            .storage
            .with_lock(
                "default-ontology",
                Box::pin(async { Ok(detached(self.seed_default_ontology()).await) }),
            )
            .await?
    }

    async fn seed_default_ontology(&self) -> Result<GraphOntology, Fault> {
        let target = DEFAULT_ONTOLOGY_GRAPH;
        let needs_import = match self.inner.graphs.get(target).await? {
            None => {
                self.create_ontology_graph(target).await?;
                true
            }
            Some(meta) => {
                if !meta.ontology_ref.is_metamodel() {
                    return Err(Fault::bad_request(format!(
                        "graph {target} is not a schema graph"
                    )));
                }
                let store = self.inner.graphs.open_graph(target).await?.ok_or_else(|| {
                    Fault::not_found(format!("schema graph {target} does not exist"))
                })?;
                let rev = store.storage().revision().await?;
                let current = self.compiled_ontology(target, rev).await?;
                default_ontology_needs_sync(&current, default_ontology())
            }
        };

        if needs_import {
            let graph_name = GraphName::parse(target)
                .ok_or_else(|| Fault::bad_request(format!("invalid schema graph {target}")))?;
            let access = Access {
                actor: Actor {
                    principal: LOCAL.to_owned(),
                    token: "boot".to_owned(),
                    on_behalf_of: None,
                },
                grants: Grants::new(Scopes::default(), vec![(graph_name.clone(), Scopes::ALL)]),
                catalog: CatalogScopes::default(),
                delegate: false,
            };
            let permit = access
                .permit::<Write>(&graph_name)
                .map_err(|e| Fault::internal(e.to_string()))?;
            self.import_ontology(target, &default_document(), permit)
                .await?;
        }

        let binding = self.pin_ontology_ref(target, None).await?;
        self.inner
            .graphs
            .record_default_ontology_binding(&binding)
            .await?;
        Ok(binding)
    }

    fn join_or_spawn_open(&self, name: &str) -> watch::Receiver<Option<OpenOutcome>> {
        let mut flights = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(rx) = flights.get(name) {
            return rx.clone();
        }
        let (tx, rx) = watch::channel(None);
        flights.insert(name.to_owned(), rx.clone());
        self.inner
            .opening_now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned());
        drop(flights);
        let inner = Arc::clone(&self.inner);
        let owned = name.to_owned();
        tokio::spawn(async move {
            let mut guard = InFlightGuard {
                inner: Arc::clone(&inner),
                name: owned.clone(),
                active: true,
            };
            let gate = inner.gate(&owned);
            let _one = gate.lock().await;
            let outcome = inner.open_locked(&owned).await;
            guard.clear();
            let _ = tx.send(Some(outcome));
        });
        rx
    }

    pub async fn get(&self, name: &str) -> Result<Arc<MemoryService<PostgresStorage>>, Fault> {
        self.get_with_timings(name).await.map(|(svc, _)| svc)
    }

    pub async fn get_with_timings(&self, name: &str) -> OpenOutcome {
        if let Some(svc) = self.inner.current(name).await? {
            return Ok((svc, OpenTimings::default()));
        }
        let mut rx = self.join_or_spawn_open(name);
        match rx.wait_for(Option::is_some).await {
            Ok(outcome) => outcome
                .as_ref()
                .cloned()
                .unwrap_or_else(|| Err(Fault::internal(format!("open task for {name} empty")))),
            Err(_) => Err(Fault::internal(format!("open task for {name} aborted"))),
        }
    }

    pub async fn get_bounded(
        &self,
        name: &str,
        timeout: Duration,
    ) -> Result<Arc<MemoryService<PostgresStorage>>, Fault> {
        if let Some(svc) = self.inner.current(name).await? {
            return Ok(svc);
        }
        let mut rx = self.join_or_spawn_open(name);
        match tokio::time::timeout(timeout, rx.wait_for(Option::is_some)).await {
            Ok(Ok(outcome)) => outcome
                .as_ref()
                .cloned()
                .unwrap_or_else(|| Err(Fault::internal(format!("open task for {name} empty"))))
                .map(|(svc, _)| svc),
            Ok(Err(_)) => Err(Fault::internal(format!("open task for {name} aborted"))),
            Err(_) => Err(Fault::warming(format!(
                "graph {name} is warming up; retry shortly"
            ))),
        }
    }

    #[must_use]
    pub fn held_names(&self) -> Vec<String> {
        self.inner
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn held_services(&self) -> Vec<(String, Arc<MemoryService<PostgresStorage>>)> {
        self.inner
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(name, held)| (name.clone(), Arc::clone(&held.svc)))
            .collect()
    }

    pub async fn evict(&self) -> Vec<String> {
        self.inner.evict_locked().await
    }

    pub async fn tidy(&self, now: Instant) {
        self.evict().await;
        for (_, svc) in self.held_services() {
            svc.queries.forget_old();
            svc.node_bm25.forget_old(now);
        }
    }
}

fn default_ontology_needs_sync(current: &CompiledOntology, expected: &CompiledOntology) -> bool {
    current.schema != expected.schema || current.vocab != expected.vocab
}

fn validate_graph_against_ontology(
    nodes: &[Node],
    edges: &[Edge],
    compiled: &CompiledOntology,
) -> Result<(), Fault> {
    let mut node_kinds: HashMap<&str, &str> = HashMap::with_capacity(nodes.len());
    for node in nodes {
        node_kinds.insert(node.id.as_str(), node.kind.as_str());
    }
    for node in nodes {
        if node.provenance.contains_key(DERIVED) {
            continue;
        }
        if node.content.is_some() {
            if !compiled.vocab.accepts_category(&node.kind) {
                return Err(Fault::bad_request(format!(
                    "memory {} has category {:?}, which is not allowed by target schema",
                    node.id, node.kind
                )));
            }
            continue;
        }
        compiled
            .schema
            .validate_node(&node.kind, &node.properties)
            .map_err(|err| {
                Fault::bad_request(format!("node {} fails target schema: {err}", node.id))
            })?;
    }
    for edge in edges {
        if edge.provenance.contains_key(DERIVED) {
            continue;
        }
        if edge.provenance.get("field").and_then(Value::as_str) == Some("links") {
            if !compiled.vocab.is_link(&edge.kind) {
                return Err(Fault::bad_request(format!(
                    "edge {} has link type {:?}, which is not allowed by target schema",
                    edge.id, edge.kind
                )));
            }
            continue;
        }
        let Some(&from_kind) = node_kinds.get(edge.from.as_str()) else {
            return Err(Fault::bad_request(format!(
                "edge {} source node {} is not an open node",
                edge.id, edge.from
            )));
        };
        let Some(&to_kind) = node_kinds.get(edge.to.as_str()) else {
            return Err(Fault::bad_request(format!(
                "edge {} target node {} is not an open node",
                edge.id, edge.to
            )));
        };
        compiled
            .schema
            .validate_edge(&edge.kind, from_kind, to_kind, &edge.properties)
            .map_err(|err| {
                Fault::bad_request(format!("edge {} fails target schema: {err}", edge.id))
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::core::compat::Env;
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use crate::store::port::StorageLike;
    use crate::store::schema::DEFAULT_GRAPH;
    use crate::store::testing::TempDir;

    use super::*;
    use crate::service::config::parse_config;
    use crate::service::service::NodeView;
    use crate::service::service::projection::Projection;
    use crate::store::testing::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";

    fn mem(id: &str, content: &str) -> MemoryWrite {
        let mut fm = MemoryFrontmatter::new(id, "fact", AT, AT, "test", "team");
        fm.set("status", "active");
        MemoryWrite {
            frontmatter: fm,
            content: content.to_owned(),
        }
    }

    async fn open(dir: &TempDir, megabytes: u32) -> (Arc<Graphs>, String, GraphServices) {
        let graphs = Arc::new(Graphs::new(dir.store().clone()));
        let name = format!("g{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        graphs
            .create_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let raw = serde_json::json!({"projection_memory_mb": megabytes});
        let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let services = GraphServices::new(Arc::clone(&graphs), deps);
        (graphs, name, services)
    }

    async fn service(services: &GraphServices, name: &str) -> Arc<MemoryService<PostgresStorage>> {
        services.get(name).await.unwrap_or_else(|e| panic!("{e}"))
    }

    async fn read(svc: &MemoryService<PostgresStorage>) -> Arc<Projection> {
        svc.projections
            .get(svc.storage(), "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn a_graph_gets_one_service_on_its_own_storage() {
        let dir = temp_dir("memory-graph-services-");
        let (graphs, name, services) = open(&dir, 4096).await;
        let default = service(&services, DEFAULT_GRAPH).await;
        let named = service(&services, &name).await;
        assert!(Arc::ptr_eq(&named, &service(&services, &name).await));
        assert_eq!(
            services.get("absent").await.err(),
            Some(Fault::not_found("graph absent does not exist"))
        );

        named
            .storage()
            .write_memory(mem("mem-0000009a", "kept in one graph"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read(&named).await.bm25.size(), 1);
        assert_eq!(read(&default).await.bm25.size(), 0);

        drop(services);
        graphs
            .drop_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn the_graphs_of_one_registry_share_the_configured_budget() {
        let dir = temp_dir("memory-graph-services-");
        let (graphs, name, services) = open(&dir, 1).await;
        let default = service(&services, DEFAULT_GRAPH).await;
        let named = service(&services, &name).await;
        let content = "budget ".repeat(2048);
        for svc in [&default, &named] {
            for i in 0..12 {
                svc.storage()
                    .write_memory(mem(&format!("mem-000000b{i:x}"), &content))
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
            }
        }
        let first = read(&default).await;
        assert!(first.bytes < 1024 * 1024);
        assert!(Arc::ptr_eq(&first, &read(&default).await));

        let other = read(&named).await;
        assert!(first.bytes + other.bytes > 1024 * 1024);
        assert!(!Arc::ptr_eq(&first, &read(&default).await));

        drop(services);
        graphs
            .drop_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn drop_graph_prevents_held_handles_from_falling_back_to_default() {
        let dir = temp_dir("memory-graph-drop-fallback-");
        let (_graphs, name, services) = open(&dir, 64).await;
        let default = service(&services, DEFAULT_GRAPH).await;
        let named = service(&services, &name).await;

        assert!(
            services.drop_graph(DEFAULT_GRAPH).await.is_err(),
            "default graph cannot be dropped"
        );
        assert!(
            services.get(DEFAULT_GRAPH).await.is_ok(),
            "default graph must remain open after refused drop"
        );

        assert!(
            services
                .drop_graph(&name)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );

        assert!(
            named.storage().nodes_at(None).await.is_err(),
            "held storage for dropped graph must error instead of touching default"
        );
        assert!(
            default.storage().nodes_at(None).await.is_ok(),
            "default graph stays reachable"
        );
    }

    async fn open_limited(dir: &TempDir, limits: OpenLimits) -> (Arc<Graphs>, GraphServices) {
        let graphs = Arc::new(Graphs::new(dir.store().clone()));
        let cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let services = GraphServices::with_limits(Arc::clone(&graphs), deps, limits);
        (graphs, services)
    }

    async fn new_graph(graphs: &Graphs) -> String {
        let name = format!("g{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        graphs
            .create_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        name
    }

    #[tokio::test]
    async fn a_rebind_or_drop_on_one_replica_is_seen_by_the_next_get_on_another() {
        let dir = temp_dir("memory-graph-replicas-");
        let (graphs_a, a) = open_limited(&dir, OpenLimits::default()).await;
        let (_graphs_b, b) = open_limited(&dir, OpenLimits::default()).await;
        let name = new_graph(&graphs_a).await;

        let before = service(&b, &name).await;
        assert!(Arc::ptr_eq(&before, &service(&b, &name).await));

        a.bind_ontology(&name, CreateGraphOntology::None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let after = service(&b, &name).await;
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(Arc::ptr_eq(&after, &service(&b, &name).await));

        assert!(a.drop_graph(&name).await.unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(
            b.get(&name).await.err(),
            Some(Fault::not_found(format!("graph {name} does not exist")))
        );
        assert!(b.held_names().iter().all(|held| held != &name));
    }

    async fn new_pinned_graph(services: &GraphServices) -> (String, String) {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (name, schema) = (format!("g{}", &id[..12]), format!("s{}", &id[..12]));
        services
            .create_ontology_graph(&schema)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let pin = CreateGraphOntology::Ref {
            graph: schema.clone(),
            revision: None,
        };
        services
            .create_graph(&name, pin)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        (name, schema)
    }

    #[tokio::test]
    async fn a_graph_that_was_dropped_with_its_schema_is_the_one_reported_missing() {
        let dir = temp_dir("memory-graph-pinned-drop-");
        let (_graphs_a, a) = open_limited(&dir, OpenLimits::default()).await;
        let (_graphs_b, b) = open_limited(&dir, OpenLimits::default()).await;
        let (name, schema) = new_pinned_graph(&a).await;
        let held = service(&b, &name).await;
        assert!(Arc::ptr_eq(&held, &service(&b, &name).await));

        for graph in [&name, &schema] {
            assert!(a.drop_graph(graph).await.unwrap_or_else(|e| panic!("{e}")));
        }
        assert_eq!(
            b.get(&name).await.err(),
            Some(Fault::not_found(format!("graph {name} does not exist")))
        );
    }

    #[tokio::test]
    async fn open_graphs_beyond_the_cap_evict_the_least_recently_used() {
        let dir = temp_dir("memory-graph-cap-");
        let limits = OpenLimits {
            max: 2,
            idle: Duration::from_secs(3600),
        };
        let (graphs, services) = open_limited(&dir, limits).await;
        let a = new_graph(&graphs).await;
        let b = new_graph(&graphs).await;
        let _default = service(&services, DEFAULT_GRAPH).await;
        let first_a = service(&services, &a).await;
        let _b = service(&services, &b).await;

        let mut held = services.held_names();
        held.sort();
        let mut want = vec![DEFAULT_GRAPH.to_owned(), b.clone()];
        want.sort();
        assert_eq!(held, want);
        assert!(
            first_a.storage().nodes_at(None).await.is_ok(),
            "an evicted handle still in use keeps working"
        );
        assert!(!Arc::ptr_eq(&first_a, &service(&services, &a).await));

        drop(services);
        for name in [&a, &b] {
            graphs
                .drop_graph(name)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
    }

    #[tokio::test]
    async fn idle_graphs_are_evicted_but_the_default_graph_stays() {
        let dir = temp_dir("memory-graph-idle-");
        let limits = OpenLimits {
            max: MAX_OPEN_GRAPHS,
            idle: Duration::ZERO,
        };
        let (graphs, services) = open_limited(&dir, limits).await;
        let a = new_graph(&graphs).await;
        let _default = service(&services, DEFAULT_GRAPH).await;
        let _ = service(&services, &a).await;
        services.evict().await;
        assert_eq!(services.held_names(), vec![DEFAULT_GRAPH.to_owned()]);

        drop(services);
        graphs
            .drop_graph(&a)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn a_graph_stays_open_for_a_night_and_closes_after_a_day_without_use() {
        let dir = temp_dir("memory-graph-night-");
        let (graphs, services) = open_limited(&dir, OpenLimits::default()).await;
        let a = new_graph(&graphs).await;
        let _ = service(&services, &a).await;
        let hours = |n: u64| Instant::now() + Duration::from_secs(n * 60 * 60);
        assert!(services.inner.pick_evictions(hours(12)).is_empty());
        assert_eq!(services.inner.pick_evictions(hours(25)), vec![a.clone()]);

        drop(services);
        graphs
            .drop_graph(&a)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn the_index_of_a_search_is_dropped_when_unused_while_its_graph_stays_open() {
        let dir = temp_dir("memory-graph-index-");
        let (_graphs, services) = open_limited(&dir, OpenLimits::default()).await;
        let svc = service(&services, DEFAULT_GRAPH).await;
        svc.storage()
            .write_memory(mem("mem-0000009c", "amber renderer"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("tester");
        let graph = GraphName::default();
        let found = async || {
            let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
            svc.search_lexical(permit, NodeView::default(), "amber", 5, None)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .hits
                .len()
        };
        let minutes = |n: u64| Instant::now() + Duration::from_secs(n * 60);
        assert_eq!(found().await, 1);
        services.tidy(minutes(10)).await;
        assert!(svc.node_bm25.is_held());
        services.tidy(minutes(20)).await;
        assert!(!svc.node_bm25.is_held());
        assert_eq!(services.held_names(), [DEFAULT_GRAPH.to_owned()]);
        assert_eq!(found().await, 1);
        assert!(svc.node_bm25.is_held());
    }

    #[test]
    fn default_ontology_sync_detects_drift_and_stays_idempotent() {
        let expected = default_ontology();

        let mut matching = compile_document(&default_document()).unwrap_or_else(|e| panic!("{e}"));
        matching.ontology_graph = Some(DEFAULT_ONTOLOGY_GRAPH.to_owned());
        matching.ontology_revision = Some(1);
        assert!(!default_ontology_needs_sync(&matching, expected));

        let mut stale_doc = default_document();
        for nt in &mut stale_doc.node_types {
            match nt.name.as_str() {
                "fact" => nt.base_importance = Some(0.4),
                "decision" => nt.base_importance = Some(0.75),
                "correction" => nt.base_importance = Some(0.6),
                _ => {}
            }
        }
        let stale = compile_document(&stale_doc).unwrap_or_else(|e| panic!("{e}"));
        assert!(default_ontology_needs_sync(&stale, expected));

        let empty = compile_ontology(&[], &[], Some(DEFAULT_ONTOLOGY_GRAPH), Some(0))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(default_ontology_needs_sync(&empty, expected));
    }

    #[tokio::test]
    async fn ensure_default_ontology_upgrades_stale_revision_idempotently() {
        let dir = temp_dir("memory-default-ontology-upgrade-");
        let graphs = Arc::new(Graphs::new(dir.store().clone()));
        let cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let services = GraphServices::new(Arc::clone(&graphs), deps);

        services
            .create_ontology_graph(DEFAULT_ONTOLOGY_GRAPH)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mut stale_doc = default_document();
        for nt in &mut stale_doc.node_types {
            match nt.name.as_str() {
                "fact" => nt.base_importance = Some(0.4),
                "decision" => nt.base_importance = Some(0.75),
                "correction" => nt.base_importance = Some(0.6),
                _ => {}
            }
        }
        let graph_name = GraphName::parse(DEFAULT_ONTOLOGY_GRAPH)
            .unwrap_or_else(|| panic!("invalid default schema graph"));
        let access = Access {
            actor: Actor {
                principal: LOCAL.to_owned(),
                token: "test".to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(Scopes::default(), vec![(graph_name.clone(), Scopes::ALL)]),
            catalog: CatalogScopes::default(),
            delegate: false,
        };
        let permit = access
            .permit::<Write>(&graph_name)
            .unwrap_or_else(|e| panic!("{e}"));
        let seeded = services
            .import_ontology(DEFAULT_ONTOLOGY_GRAPH, &stale_doc, permit)
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let upgraded = services
            .ensure_default_ontology()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let GraphOntology::Pinned(upgraded_ref) = &upgraded else {
            panic!("expected pinned default schema, got {upgraded:?}");
        };
        assert_eq!(upgraded_ref.graph, DEFAULT_ONTOLOGY_GRAPH);
        assert!(upgraded_ref.revision > seeded.revision);

        let compiled_new = services
            .compiled_ontology(DEFAULT_ONTOLOGY_GRAPH, upgraded_ref.revision)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(compiled_new.vocab.base_importance("fact"), 0.35);
        assert_eq!(compiled_new.vocab.base_importance("decision"), 0.55);
        assert_eq!(compiled_new.vocab.base_importance("correction"), 0.75);

        let compiled_old = services
            .compiled_ontology(DEFAULT_ONTOLOGY_GRAPH, seeded.revision)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(compiled_old.vocab.base_importance("decision"), 0.75);

        let second = services
            .ensure_default_ontology()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(second, upgraded);

        drop(services);
        graphs
            .drop_graph(DEFAULT_ONTOLOGY_GRAPH)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn an_ontology_erase_on_one_replica_is_compiled_by_another() {
        let dir = temp_dir("memory-ontology-replicas-");
        let (graphs_a, a) = open_limited(&dir, OpenLimits::default()).await;
        let (_graphs_b, b) = open_limited(&dir, OpenLimits::default()).await;
        a.create_ontology_graph(DEFAULT_ONTOLOGY_GRAPH)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let graph_name = GraphName::parse(DEFAULT_ONTOLOGY_GRAPH)
            .unwrap_or_else(|| panic!("invalid default schema graph"));
        let access = Access {
            actor: Actor {
                principal: LOCAL.to_owned(),
                token: "test".to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(Scopes::default(), vec![(graph_name.clone(), Scopes::ALL)]),
            catalog: CatalogScopes::default(),
            delegate: false,
        };
        let permit = access
            .permit::<Write>(&graph_name)
            .unwrap_or_else(|e| panic!("{e}"));
        let seeded = a
            .import_ontology(DEFAULT_ONTOLOGY_GRAPH, &default_document(), permit)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let pinned_name = format!("p{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        a.create_graph(
            &pinned_name,
            CreateGraphOntology::Ref {
                graph: DEFAULT_ONTOLOGY_GRAPH.to_owned(),
                revision: Some(seeded.revision),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let before = b
            .compiled_ontology(DEFAULT_ONTOLOGY_GRAPH, seeded.revision)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(before.vocab.base_importance("decision"), 0.55);
        let pinned_before = service(&b, &pinned_name).await;
        assert_eq!(pinned_before.vocab().base_importance("decision"), 0.55);
        assert!(Arc::ptr_eq(
            &pinned_before,
            &service(&b, &pinned_name).await
        ));

        let svc = service(&a, DEFAULT_ONTOLOGY_GRAPH).await;
        let nodes = svc
            .storage()
            .nodes_at(None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let decision = nodes
            .iter()
            .find(|n| n.properties.get("name") == Some(&Value::from("decision")))
            .unwrap_or_else(|| panic!("decision node type is seeded"));
        assert!(
            svc.storage()
                .erase_node(&decision.id)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );

        let pinned_after = service(&b, &pinned_name).await;
        assert!(!Arc::ptr_eq(&pinned_before, &pinned_after));
        assert_ne!(pinned_after.vocab().base_importance("decision"), 0.55);
        assert!(Arc::ptr_eq(&pinned_after, &service(&b, &pinned_name).await));

        let after = b
            .compiled_ontology(DEFAULT_ONTOLOGY_GRAPH, seeded.revision)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(after.vocab.base_importance("decision"), 0.55);

        drop((a, b));
        graphs_a
            .drop_graph(&pinned_name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        graphs_a
            .drop_graph(DEFAULT_ONTOLOGY_GRAPH)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn per_graph_open_does_not_block_a_second_graph() {
        use tokio::sync::Notify;

        let dir = temp_dir("memory-graph-per-graph-open-");
        let graphs = Arc::new(Graphs::new(dir.store().clone()));
        let slow = new_graph(&graphs).await;
        let fast = new_graph(&graphs).await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let slow_name = slow.clone();
        let entered_hook = Arc::clone(&entered);
        let release_hook = Arc::clone(&release);
        let hook: DeriveHook = Arc::new(move |name: &str| {
            let matches = name == slow_name;
            let entered = Arc::clone(&entered_hook);
            let release = Arc::clone(&release_hook);
            Box::pin(async move {
                if matches {
                    entered.notify_one();
                    release.notified().await;
                }
            })
        });

        let cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let services = Arc::new(GraphServices::with_limits_and_hook(
            Arc::clone(&graphs),
            deps,
            OpenLimits::default(),
            Some(hook),
        ));

        let slow_services = Arc::clone(&services);
        let slow_arg = slow.clone();
        let slow_task = tokio::spawn(async move { slow_services.get(&slow_arg).await });

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("slow graph never reached derive hook"));

        assert!(
            services.warming_names().iter().any(|n| n == &slow),
            "warming_names should contain {slow}: {:?}",
            services.warming_names()
        );

        let bounded = services
            .get_bounded(&slow, Duration::from_millis(50))
            .await
            .err();
        assert!(
            matches!(bounded, Some(Fault::Service(ref e)) if e.code == ServiceCode::Warming),
            "expected warming fault while {slow} is blocked, got {bounded:?}"
        );

        let fast_svc = tokio::time::timeout(Duration::from_secs(5), services.get(&fast))
            .await
            .unwrap_or_else(|_| panic!("second graph open was blocked by {slow}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fast_svc.graph().as_str(), fast);

        release.notify_one();
        let slow_svc = tokio::time::timeout(Duration::from_secs(5), slow_task)
            .await
            .unwrap_or_else(|_| panic!("slow graph open did not finish after release"))
            .unwrap_or_else(|e| panic!("join error: {e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(slow_svc.graph().as_str(), slow);
        assert!(services.warming_names().is_empty());

        drop(services);
        for name in [&slow, &fast] {
            graphs
                .drop_graph(name)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
    }
}
