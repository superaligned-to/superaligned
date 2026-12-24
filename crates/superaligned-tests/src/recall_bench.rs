use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use superaligned_engine::core::access::{Access, GraphName};
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::graph::store::GraphStore;
use superaligned_engine::memory::recall::{
    RecallDeps, RecallRequest, RecallResult, cap_of, recall,
};
use superaligned_engine::memory::service::{
    RecallIn, RecallOverrides, graph_options_of, recall_settings,
};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::entity_alias::read_alias_table;
use superaligned_engine::service::service::{
    ArmedSearch, Clock, MemoryService, ServiceDeps, snapshot,
};
use superaligned_engine::store::port::StorageLike;
use superaligned_engine::store::postgres::PostgresStorage;
use superaligned_engine::store::testing::store_at;

#[derive(Clone, Debug)]
pub struct Prompt {
    pub text: String,
    pub overrides: RecallOverrides,
}

pub struct Bench {
    pub svc: Arc<MemoryService<PostgresStorage>>,
    pub storage: Arc<PostgresStorage>,
    pub write_namespace: String,
}

pub async fn open_bench(work: &Path, ns: &str, clock: Clock) -> Result<Bench, String> {
    let storage = Arc::new(store_at(work));
    let svc = open_service(storage.clone(), ns, clock).await?;
    Ok(Bench {
        svc,
        storage,
        write_namespace: ns.to_owned(),
    })
}

async fn open_service<S: StorageLike + 'static>(
    storage: Arc<S>,
    ns: &str,
    clock: Clock,
) -> Result<Arc<MemoryService<S>>, String> {
    let cfg = parse_config(&Value::Object(serde_json::Map::new()), &Env::new())
        .map_err(|e| e.to_string())?;
    let mut deps = ServiceDeps::new(cfg, storage);
    deps.clock = clock;
    let engine = MemoryService::open_graph(deps, ns).map_err(|e| e.to_string())?;
    Ok(Arc::new(engine))
}

impl Bench {
    #[must_use]
    pub fn access(&self) -> Access {
        Access::full(superaligned_engine::core::access::LOCAL)
    }

    #[must_use]
    pub fn graph(&self) -> GraphName {
        GraphName::parse(&self.write_namespace).unwrap_or_default()
    }

    pub fn recall_in(&self, p: &Prompt) -> RecallIn {
        let mut req = RecallIn::new(&p.text);
        req.overrides = p.overrides.clone();
        req
    }

    pub async fn reference(&self, p: &Prompt, now_ms: f64) -> Result<RecallResult, String> {
        let req = self.recall_in(p);
        let settings = recall_settings(&req.overrides);
        let limit = cap_of(settings.limit as i64);
        let rreq = RecallRequest {
            prompt: p.text.clone(),
            namespace: self.write_namespace.clone(),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: req.overrides.trace,
            include_derived: req.overrides.include_derived,
            include_archived: req.overrides.include_archived,
            workspace: req.workspace.clone(),
            strict_workspace: settings.strict_workspace,
            min_relevance: settings.min_relevance,
            principal: req.principal.clone(),
        };
        let snap = snapshot(&*self.storage, &self.write_namespace)
            .await
            .map_err(|e| e.to_string())?;
        let aliases = read_alias_table(&*self.storage, &self.write_namespace)
            .await
            .map_err(|e| e.to_string())?;
        let vocab = crate::vocab();
        let mut search = ArmedSearch::new(&snap);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
        let view = store.view(&self.write_namespace);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
            aliases: Some(&aliases),
            entities: None,
            vocab: &vocab,
        };
        recall(deps, &rreq, None).map_err(|e| e.message)
    }
}
