//! One memory service per graph of an installation, opened on first use.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, PoisonError};

use bfm_store::postgres::{Graphs, PostgresStorage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, StateBinding, bind_state_store};
use bfm_store::schema::DEFAULT_GRAPH;
use bfm_store::vectors::AnyVectorStore;
use tokio::sync::Mutex;

use super::projection::Budget;
use super::{MemoryService, ServiceDeps};
use crate::fault::Fault;

struct Open {
    svc: Arc<MemoryService<PostgresStorage>>,
    _root: Option<StateBinding>,
}

/// The services of one installation, one per graph, sharing one projection
/// memory budget. `default` runs on the dependencies given at construction;
/// every other graph runs on a copy of them with its own storage and its own
/// state root, `<data_dir>/graphs/<name>`, bound to that graph's schema.
pub struct GraphServices {
    graphs: Arc<Graphs>,
    deps: ServiceDeps<PostgresStorage>,
    budget: Arc<Budget>,
    open: std::sync::Mutex<HashMap<String, Open>>,
    opening: Mutex<()>,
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
        }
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
        let mut deps = self.deps.clone();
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
    use bfm_core::compat::Env;
    use bfm_core::types::{MemoryFrontmatter, MemoryWrite};
    use bfm_store::port::{StateStore, StorageLike};
    use bfm_store::registry::write_state_file;
    use bfm_store::testing::TempDir;

    use super::*;
    use crate::config::parse_config;
    use crate::service::projection::Projection;
    use crate::test_support::temp_dir;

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
        let text = bfm_core::metrics::render();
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
}
