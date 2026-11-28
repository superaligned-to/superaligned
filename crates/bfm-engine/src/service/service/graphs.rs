//! One memory service per graph of an installation, opened on first use.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use crate::core::access::{
    Access, Actor, CatalogScopes, Grants, GraphName, LOCAL, OntologyAdmin, Permit, Scope, Scopes,
    Write,
};
use crate::core::ontology::{
    CompiledOntology, CreateGraphOntology, GraphOntology, OntologyDocument, OntologyRef,
    compile_ontology,
};
use crate::store::postgres::{Graph, Graphs, PostgresStorage};
use crate::store::postgres_vectors::ensure_vector_schema;
use crate::store::registry::{AnyStateStore, StateBinding, bind_state_store};
use crate::store::schema::DEFAULT_GRAPH;
use crate::store::vectors::AnyVectorStore;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::batch::MutationBatchRequest;
use super::deps::SharedOntologyCache;
use super::projection::Budget;
use super::{MemoryService, ServiceDeps};
use crate::service::config::Config;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::profile::{
    OntologyFormat, document_to_batch_ops, document_to_profile_toml, parse_ontology_payload,
    profile_to_document, render_ontology_payload, validate_ontology_document,
};

/// Result of importing an ontology document into an ontology graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OntologyImportOutcome {
    pub graph: String,
    pub revision: i64,
    pub node_types: usize,
    pub edge_types: usize,
}

/// Maps a profile id (such as `"default"` or `"coding"`) to its ontology graph
/// name in the catalog (e.g. `"ontology_default"`).
#[must_use]
pub fn default_ontology_graph_name(profile_id: &str) -> String {
    let mut sanitized = String::with_capacity(profile_id.len());
    for ch in profile_id.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    format!("ontology_{sanitized}")
}

struct Open {
    svc: Arc<MemoryService<PostgresStorage>>,
    _root: Option<StateBinding>,
}

/// The services of one installation, one per graph, sharing one projection
/// memory budget and a compiled ontology cache keyed by `(ontology_graph, revision)`.
/// `default` runs on the dependencies given at construction; every other graph
/// runs on a copy of them with its own storage and its own state root,
/// `<data_dir>/graphs/<name>`, bound to that graph's schema.
pub struct GraphServices {
    graphs: Arc<Graphs>,
    deps: ServiceDeps<PostgresStorage>,
    budget: Arc<Budget>,
    open: std::sync::Mutex<HashMap<String, Open>>,
    opening: Mutex<()>,
    ontology_cache: SharedOntologyCache,
}

impl GraphServices {
    /// `deps` are the `default` graph's: its storage, and a `data_dir` the
    /// caller has bound to that graph's state store.
    #[must_use]
    pub fn new(graphs: Arc<Graphs>, deps: ServiceDeps<PostgresStorage>) -> Self {
        let budget = Arc::new(Budget::megabytes(deps.cfg.projection_memory_mb));
        Self {
            graphs,
            deps,
            budget,
            open: std::sync::Mutex::default(),
            opening: Mutex::default(),
            ontology_cache: Arc::new(RwLock::default()),
        }
    }

    #[must_use]
    pub fn graphs(&self) -> &Arc<Graphs> {
        &self.graphs
    }

    /// Compiles and caches the ontology stored in `ontology_graph` at `revision`.
    pub async fn compiled_ontology(
        &self,
        ontology_graph: &str,
        revision: i64,
    ) -> Result<Arc<CompiledOntology>, Fault> {
        let key = (ontology_graph.to_owned(), revision);
        if let Some(hit) = self
            .ontology_cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(Arc::clone(hit));
        }

        let store = self
            .graphs
            .open_graph(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("ontology graph {ontology_graph} does not exist"))
            })?;
        let current_rev = store.storage().revision().await?;
        if revision < 0 || revision > current_rev {
            return Err(Fault::bad_request(format!(
                "ontology graph {ontology_graph} revision {revision} is out of range (current: {current_rev})"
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
            .insert(key, Arc::clone(&compiled));
        Ok(compiled)
    }

    /// Creates a new graph with tri-state ontology selection:
    /// - `Ref { graph, revision }` pins that ontology graph and revision (or its current revision).
    /// - `None` creates a schemaless graph.
    /// - `Default` resolves `cfg.default_ontology`.
    /// - `Metamodel` creates an ontology graph governed by the fixed metamodel.
    pub async fn create_graph(
        &self,
        name: &str,
        ontology: CreateGraphOntology,
    ) -> Result<Graph, Fault> {
        let binding = self.resolve_create_ontology(ontology).await?;
        self.graphs
            .create_graph_with(name, &[], &binding)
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
        self.graphs
            .get(name)
            .await?
            .ok_or_else(|| Fault::internal(format!("created graph {name} missing from catalog")))
    }

    /// Creates a new ontology graph governed by the fixed metamodel.
    pub async fn create_ontology_graph(&self, name: &str) -> Result<Graph, Fault> {
        self.create_graph(name, CreateGraphOntology::Metamodel)
            .await
    }

    /// Drops `name` from the catalog, evicting any open service and cached
    /// compiled ontologies for it. Returns `false` when the catalog did not
    /// list `name`.
    pub async fn drop_graph(&self, name: &str) -> Result<bool, Fault> {
        if name == crate::store::schema::DEFAULT_GRAPH {
            return Err(Fault::bad_request("default graph cannot be dropped"));
        }
        if crate::core::access::GraphName::parse(name).is_none() {
            return Err(Fault::bad_request(format!("Invalid graph name: {name}")));
        }
        let _one = self.opening.lock().await;
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        self.ontology_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(g, _), _| g != name);
        let graph_dir = Path::new(&self.deps.cfg.data_dir).join("graphs").join(name);
        crate::service::embeddings::vector_store::evict_vector_stores(&graph_dir);
        let dropped = self.graphs.drop_graph(name).await.map_err(|err| {
            let msg = err.to_string();
            if msg.contains("default graph cannot be dropped") || msg.contains("Invalid graph name")
            {
                Fault::bad_request(msg)
            } else {
                Fault::from(err)
            }
        })?;
        if dropped {
            crate::core::metrics::remove_graph(name);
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
                let default_id = self.deps.cfg.default_ontology.trim();
                if default_id == "none" {
                    return Ok(GraphOntology::None);
                }
                let candidate = if self
                    .graphs
                    .get(default_id)
                    .await?
                    .is_some_and(|g| g.ontology_ref.is_metamodel())
                {
                    default_id.to_owned()
                } else {
                    default_ontology_graph_name(default_id)
                };
                self.pin_ontology_ref(&candidate, None).await
            }
        }
    }

    async fn pin_ontology_ref(
        &self,
        ontology_graph: &str,
        revision: Option<i64>,
    ) -> Result<GraphOntology, Fault> {
        let meta = self.graphs.get(ontology_graph).await?.ok_or_else(|| {
            Fault::not_found(format!("ontology graph {ontology_graph} does not exist"))
        })?;
        if !meta.ontology_ref.is_metamodel() {
            return Err(Fault::bad_request(format!(
                "graph {ontology_graph} is not an ontology graph"
            )));
        }
        let store = self
            .graphs
            .open_graph(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("ontology graph {ontology_graph} does not exist"))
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

    /// Imports an ontology payload (JSON or profile TOML) into `ontology_graph`
    /// through the atomic mutation batch, validating against the metamodel and
    /// screening every string against never-store rules.
    pub async fn import_ontology(
        &self,
        ontology_graph: &str,
        format: OntologyFormat,
        payload: &str,
        write: Permit<'_, Write>,
    ) -> Result<OntologyImportOutcome, Fault> {
        if write.graph().as_str() != ontology_graph {
            return Err(Fault::bad_request(format!(
                "write permit is for graph {}, not {ontology_graph}",
                write.graph()
            )));
        }
        let meta = self.graphs.get(ontology_graph).await?.ok_or_else(|| {
            Fault::not_found(format!("ontology graph {ontology_graph} does not exist"))
        })?;
        if !meta.ontology_ref.is_metamodel() {
            return Err(Fault::bad_request(format!(
                "graph {ontology_graph} is not an ontology graph"
            )));
        }

        let doc = parse_ontology_payload(format, payload).map_err(Fault::bad_request)?;
        validate_ontology_document(&doc).map_err(Fault::bad_request)?;
        let svc = self.get(ontology_graph).await?;
        let existing_nodes = svc.storage().nodes_at(None).await?;
        let existing_edges = svc.storage().edges_at(None).await?;
        let ops = document_to_batch_ops(&doc, &existing_nodes, &existing_edges);

        if !ops.is_empty() {
            svc.mutate_batch(
                Some(write),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: Some("ontology-import".to_owned()),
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

    /// Imports an ontology payload into `ontology_graph` under an
    /// `ontology-admin` permit for that graph, preserving the caller's actor.
    pub async fn import_ontology_as_admin(
        &self,
        ontology_graph: &str,
        format: OntologyFormat,
        payload: &str,
        admin: Permit<'_, OntologyAdmin>,
    ) -> Result<OntologyImportOutcome, Fault> {
        if admin.graph().as_str() != ontology_graph {
            return Err(Fault::bad_request(format!(
                "ontology-admin permit is for graph {}, not {ontology_graph}",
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
        self.import_ontology(ontology_graph, format, payload, write)
            .await
    }

    /// Exports an ontology graph at `revision` (or its current revision when `None`)
    /// as a portable [`OntologyDocument`].
    pub async fn export_ontology_document(
        &self,
        ontology_graph: &str,
        revision: Option<i64>,
    ) -> Result<OntologyDocument, Fault> {
        let store = self
            .graphs
            .open_graph(ontology_graph)
            .await?
            .ok_or_else(|| {
                Fault::not_found(format!("ontology graph {ontology_graph} does not exist"))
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

    /// Exports an ontology graph at `revision` (or its current revision when `None`)
    /// in the requested wire format (`Json` or `ProfileToml`).
    pub async fn export_ontology(
        &self,
        ontology_graph: &str,
        format: OntologyFormat,
        revision: Option<i64>,
    ) -> Result<String, Fault> {
        let doc = self
            .export_ontology_document(ontology_graph, revision)
            .await?;
        render_ontology_payload(format, &doc).map_err(Fault::internal)
    }

    /// Ensures the configured `default_ontology` is imported into an ontology graph
    /// via the public import path (when not already present) and records the
    /// resulting binding on the `default` graph if unset.
    pub async fn ensure_default_ontology(&self, cfg: &Config) -> Result<GraphOntology, Fault> {
        let default_id = cfg.default_ontology.trim();
        if default_id == "none" {
            self.graphs
                .record_default_ontology_binding(&GraphOntology::None)
                .await?;
            return Ok(GraphOntology::None);
        }

        let target = default_ontology_graph_name(default_id);
        if self.graphs.get(&target).await?.is_none() {
            self.create_ontology_graph(&target).await?;
            let (profile, _) =
                crate::service::profile::load_configured(cfg, self.deps.profile_dir.as_deref())
                    .map_err(Fault::internal)?;
            let doc = profile_to_document(&profile, Some(default_id));
            let toml = document_to_profile_toml(&doc);
            let graph_name = GraphName::parse(&target)
                .ok_or_else(|| Fault::bad_request(format!("invalid ontology graph {target}")))?;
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
            self.import_ontology(&target, OntologyFormat::ProfileToml, &toml, permit)
                .await?;
        }

        let binding = self.pin_ontology_ref(&target, None).await?;
        self.graphs
            .record_default_ontology_binding(&binding)
            .await?;
        Ok(binding)
    }

    /// The service bound to graph `name`, the same one on every call.
    ///
    /// # Errors
    ///
    /// Answers not found when the catalog does not list `name`.
    pub async fn get(&self, name: &str) -> Result<Arc<MemoryService<PostgresStorage>>, Fault> {
        if let Some(svc) = self.held(name) {
            return Ok(svc);
        }
        let _one = self.opening.lock().await;
        if let Some(svc) = self.held(name) {
            return Ok(svc);
        }
        let meta = self
            .graphs
            .get(name)
            .await?
            .ok_or_else(|| Fault::not_found(format!("graph {name} does not exist")))?;
        let mut deps = self.deps.clone();
        deps.ontology_cache = Some(Arc::clone(&self.ontology_cache));
        let mut root = None;
        if name != DEFAULT_GRAPH {
            let store = self
                .graphs
                .open_graph(name)
                .await?
                .ok_or_else(|| Fault::not_found(format!("graph {name} does not exist")))?;
            let vectors = ensure_vector_schema(&store).await?;
            let dir = Path::new(&deps.cfg.data_dir).join("graphs").join(name);
            root = Some(bind_state_store(
                &dir,
                AnyStateStore::Postgres(store.state()),
                Some(AnyVectorStore::Postgres(vectors)),
            ));
            deps.cfg.data_dir = dir.to_string_lossy().into_owned();
            deps.storage = Arc::new(store.storage());
        }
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
        svc.storage().materialize(svc.vocab()).await?;
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                name.to_owned(),
                Open {
                    svc: Arc::clone(&svc),
                    _root: root,
                },
            );
        Ok(svc)
    }

    fn held(&self, name: &str) -> Option<Arc<MemoryService<PostgresStorage>>> {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .map(|open| Arc::clone(&open.svc))
    }
}

#[cfg(test)]
mod tests {
    use crate::core::compat::Env;
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use crate::store::port::{StateStore, StorageLike};
    use crate::store::registry::write_state_file;
    use crate::store::testing::TempDir;

    use super::*;
    use crate::service::config::parse_config;
    use crate::service::service::projection::Projection;
    use crate::service::test_support::temp_dir;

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
            .create_graph(&name, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let raw = serde_json::json!({"data_dir": dir.path(), "projection_memory_mb": megabytes});
        let cfg =
            parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
        let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        let services = GraphServices::new(Arc::clone(&graphs), deps);
        (graphs, name, services)
    }

    async fn service(services: &GraphServices, name: &str) -> Arc<MemoryService<PostgresStorage>> {
        services.get(name).await.unwrap_or_else(|e| panic!("{e}"))
    }

    async fn read(svc: &MemoryService<PostgresStorage>) -> Arc<Projection> {
        svc.projections
            .get(svc.storage(), svc.data_dir(), &["team".to_owned()])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn a_graph_gets_one_service_on_its_own_storage_and_state_root() {
        let dir = temp_dir("memory-graph-services-");
        let (graphs, name, services) = open(&dir, 4096).await;
        let default = service(&services, DEFAULT_GRAPH).await;
        let named = service(&services, &name).await;
        assert!(Arc::ptr_eq(&named, &service(&services, &name).await));
        assert_eq!(default.data_dir(), dir.path());
        assert_eq!(named.data_dir(), dir.path().join("graphs").join(&name));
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
        let text = crate::core::metrics::render();
        for line in [
            format!("bfm_projection_builds_total{{graph=\"{name}\",kind=\"full\"}} 1"),
            format!("bfm_memories{{graph=\"{name}\"}} 1"),
        ] {
            assert!(text.lines().any(|l| l == line), "{line} not in:\n{text}");
        }

        write_state_file(&named.data_dir().join("state").join("probe.json"), "{}")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let store = graphs
            .open_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("the catalog lists {name}"));
        assert_eq!(
            store.state().read("state/probe.json").await.ok().flatten(),
            Some("{}".to_owned())
        );
        let outer = dir.store().state();
        for key in [
            "state/probe.json".to_owned(),
            format!("graphs/{name}/state/probe.json"),
        ] {
            assert_eq!(outer.read(&key).await.ok().flatten(), None, "{key}");
        }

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
        let named_dir = named.data_dir().to_path_buf();
        let space = crate::service::embeddings::make_space("stub", 3.0, None)
            .unwrap_or_else(|e| panic!("{e}"));
        let vs = crate::service::embeddings::vector_store::vector_store_for(
            &named_dir,
            crate::store::vectors::Owner::Node,
            &space,
        );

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
            crate::store::registry::state_store_at(&named_dir).is_err(),
            "dropped graph root must not resolve to default"
        );
        assert!(
            crate::store::registry::write_state_file(&named_dir.join("leak.txt"), "oops")
                .await
                .is_err(),
            "in-flight write against held named.data_dir() must error instead of writing to default"
        );
        assert!(
            vs.search(&[1.0, 0.0, 0.0], 5).await.is_err(),
            "held VectorStore for dropped graph must error instead of touching default"
        );
        assert!(
            crate::store::registry::read_state(
                &default
                    .data_dir()
                    .join("graphs")
                    .join(&name)
                    .join("leak.txt")
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn drop_graph_removes_graph_metric_series() {
        let dir = temp_dir("memory-graph-drop-metrics-");
        let (_graphs, name, services) = open(&dir, 64).await;
        let named = service(&services, &name).await;
        named
            .storage()
            .write_memory(mem("mem-0000009b", "metric graph node"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read(&named).await.bm25.size(), 1);
        let needle = format!("graph=\"{name}\"");
        assert!(crate::core::metrics::render().contains(&needle));

        assert!(
            services
                .drop_graph(&name)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );

        let after = crate::core::metrics::render();
        assert!(
            !after.contains(&needle),
            "dropped graph metrics leaked after drop_graph:\n{after}"
        );
    }
}
