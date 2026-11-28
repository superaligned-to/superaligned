use std::path::{Path, PathBuf};
use std::sync::Arc;

use bfm_engine::core::access::{Access, GraphName};
use bfm_engine::core::compat::Env;
use bfm_engine::core::graph::store::GraphStore;
use bfm_engine::memory::recall::{
    RecallDeps, RecallRequest, RecallResult, cap_of, recall, seed_width,
};
use bfm_engine::memory::service::{RecallIn, RecallOverrides, graph_options_of, recall_settings};
use bfm_engine::service::config::parse_config;
use bfm_engine::service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
};
use bfm_engine::service::entity_alias::read_alias_table_for_namespaces;
use bfm_engine::service::http::TransportFuture;
use bfm_engine::service::service::{
    ArmedSearch, Clock, MemoryService, ServiceDeps, arm_one, snapshot,
};
use bfm_engine::store::port::StorageLike;
use bfm_engine::store::postgres::PostgresStorage;
use bfm_engine::store::testing::store_at;
use serde_json::Value;

pub struct HashEmbeddings {
    space: EmbeddingSpace,
}

impl HashEmbeddings {
    pub fn new(model: &str, dims: u32) -> Result<Self, String> {
        let space = make_space(model, f64::from(dims), None).map_err(|e| e.message)?;
        Ok(Self { space })
    }
}

#[must_use]
pub fn hash_vector(text: &str, dims: usize) -> Vec<f64> {
    let mut x: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        x ^= u64::from(b);
        x = x.wrapping_mul(0x0100_0000_01b3);
    }
    (0..dims)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        })
        .collect()
}

impl Embeddings for HashEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Ok(self.space.clone())
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let dims = self.space.dimensions as usize;
        Box::pin(async move { Ok(texts.iter().map(|t| hash_vector(t, dims)).collect()) })
    }
}

#[derive(Clone, Debug)]
pub struct Prompt {
    pub text: String,
    pub overrides: RecallOverrides,
    pub selected: Vec<String>,
}

pub struct Bench {
    pub svc: Arc<MemoryService<PostgresStorage>>,
    pub storage: Arc<PostgresStorage>,
    pub embeddings: Arc<HashEmbeddings>,
    pub token_id: String,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub data_dir: PathBuf,
}

pub async fn open_bench(
    work: &Path,
    ns: &str,
    model: &str,
    dims: u32,
    clock: Clock,
) -> Result<Bench, String> {
    let storage = Arc::new(store_at(work));
    let embeddings = Arc::new(HashEmbeddings::new(model, dims)?);
    let svc = open_service(work, storage.clone(), embeddings.clone(), clock).await?;
    Ok(Bench {
        svc,
        storage,
        embeddings,
        token_id: "tok-bench".to_owned(),
        read_namespaces: vec![ns.to_owned()],
        write_namespace: ns.to_owned(),
        data_dir: work.to_path_buf(),
    })
}

/// The service over `storage` with no model and deterministic hash
/// embeddings, its state kept under `work`.
pub async fn open_service<S: StorageLike + 'static>(
    work: &Path,
    storage: Arc<S>,
    embeddings: Arc<dyn Embeddings>,
    clock: Clock,
) -> Result<Arc<MemoryService<S>>, String> {
    let s = |v: &str| Value::String(v.to_owned());
    let raw = Value::Object(
        vec![("data_dir".to_owned(), s(&work.to_string_lossy()))]
            .into_iter()
            .collect(),
    );
    let cfg = parse_config(&raw, &Env::new(), "/nonexistent-home").map_err(|e| e.to_string())?;
    storage
        .ensure_directories()
        .await
        .map_err(|e| e.to_string())?;
    let mut deps = ServiceDeps::new(cfg, storage);
    deps.embeddings = Some(embeddings);
    deps.clock = clock;
    let engine = MemoryService::open(deps).map_err(|e| e.to_string())?;
    Ok(Arc::new(engine))
}

impl Bench {
    #[must_use]
    pub fn access(&self) -> Access {
        Access::full(bfm_engine::core::access::LOCAL)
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
            namespaces: Some(self.read_namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let snap = snapshot(&*self.storage, &self.read_namespaces)
            .await
            .map_err(|e| e.to_string())?;
        let aliases = read_alias_table_for_namespaces(&self.data_dir, &self.read_namespaces)
            .await
            .map_err(|e| e.to_string())?;
        let emb: &dyn Embeddings = self.embeddings.as_ref();
        let vectors = arm_one(
            &self.data_dir,
            Some(emb),
            &p.text,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let vocab = crate::vocab();
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
        let view = store.view(&self.read_namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, req.overrides.max_nodes)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab: &vocab,
        };
        recall(deps, &rreq, None).map_err(|e| e.message)
    }
}
