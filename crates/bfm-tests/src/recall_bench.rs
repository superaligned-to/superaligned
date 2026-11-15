use std::path::{Path, PathBuf};
use std::sync::Arc;

use bfm_core::access::{AccessContext, Capabilities};
use bfm_core::compat::Env;
use bfm_core::graph::store::GraphStore;
use bfm_core::recall::{RecallDeps, RecallRequest, RecallResult, cap_of, recall, seed_width};
use bfm_service::config::parse_config;
use bfm_service::embeddings::{EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space};
use bfm_service::entity_alias::read_alias_table_for_namespaces;
use bfm_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use bfm_service::service::{
    ArmedSearch, Clock, MemoryService, RecallIn, RecallOverrides, ServiceDeps, arm_one,
    graph_options_of, resolve_agent_settings, snapshot,
};
use bfm_store::port::StorageLike;
use bfm_store::registry::StateBinding;
use bfm_store::sqlite::{DEFAULT_FILE, SqliteStorage, SqliteStore, open_sqlite};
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

struct Refuse;

impl Transport for Refuse {
    fn complete<'a>(
        &'a self,
        _req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("no model in the recall bench")) })
    }
}

#[derive(Clone, Debug)]
pub struct Prompt {
    pub text: String,
    pub overrides: RecallOverrides,
    pub selected: Vec<String>,
}

pub struct Bench {
    pub svc: MemoryService<SqliteStorage>,
    pub storage: Arc<SqliteStorage>,
    pub embeddings: Arc<HashEmbeddings>,
    pub token_id: String,
    pub read_namespaces: Vec<String>,
    pub write_namespace: String,
    pub data_dir: PathBuf,
    _bound: (SqliteStore, StateBinding),
}

pub async fn open_bench(
    work: &Path,
    ns: &str,
    model: &str,
    dims: u32,
    clock: Clock,
) -> Result<Bench, String> {
    let store = open_sqlite(&work.join(DEFAULT_FILE)).map_err(|e| e.to_string())?;
    let binding = store.bind(work);
    let storage = Arc::new(store.storage());
    let embeddings = Arc::new(HashEmbeddings::new(model, dims)?);
    let svc = open_service(work, storage.clone(), ns, embeddings.clone(), clock).await?;
    Ok(Bench {
        svc,
        storage,
        embeddings,
        token_id: "tok-bench".to_owned(),
        read_namespaces: vec![ns.to_owned()],
        write_namespace: ns.to_owned(),
        data_dir: work.to_path_buf(),
        _bound: (store, binding),
    })
}

/// The service over `storage` with no model and deterministic hash
/// embeddings, its state kept under `work`.
pub async fn open_service<S: StorageLike + 'static>(
    work: &Path,
    storage: Arc<S>,
    ns: &str,
    embeddings: Arc<dyn Embeddings>,
    clock: Clock,
) -> Result<MemoryService<S>, String> {
    let s = |v: &str| Value::String(v.to_owned());
    let raw = Value::Object(
        vec![
            ("data_dir".to_owned(), s(&work.to_string_lossy())),
            (
                "namespaces".to_owned(),
                Value::Array(vec![Value::Object(
                    vec![("name".to_owned(), s(ns))].into_iter().collect(),
                )]),
            ),
        ]
        .into_iter()
        .collect(),
    );
    let cfg = parse_config(&raw, &Env::new(), "/nonexistent-home").map_err(|e| e.to_string())?;
    storage
        .ensure_directories()
        .await
        .map_err(|e| e.to_string())?;
    let client = create_llm_client(LlmOptions {
        transport: Arc::new(Refuse),
        max_in_flight: 1,
        max_queue: 1,
        models: Box::new(|| ("none".to_owned(), "none".to_owned())),
    });
    let mut deps = ServiceDeps::new(cfg, storage, Arc::new(client));
    deps.embeddings = Some(embeddings);
    deps.clock = clock;
    MemoryService::open(deps).await.map_err(|e| e.to_string())
}

impl Bench {
    pub fn access_context(&self) -> AccessContext<'_> {
        AccessContext {
            token_id: &self.token_id,
            read_namespaces: &self.read_namespaces,
            write_namespace: &self.write_namespace,
            capabilities: Capabilities::default(),
        }
    }

    pub fn recall_in(&self, p: &Prompt) -> RecallIn {
        let mut req = RecallIn::new(&p.text);
        req.overrides = p.overrides.clone();
        req
    }

    pub async fn reference(&self, p: &Prompt, now_ms: f64) -> Result<RecallResult, String> {
        let svc = &self.svc;
        let req = self.recall_in(p);
        let eff = svc.settings().read().await;
        let settings = resolve_agent_settings(&eff, &self.token_id, &req.overrides);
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
            &self.write_namespace,
            Some(&self.read_namespaces),
            &p.text,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()));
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
        };
        recall(deps, &rreq).map_err(|e| e.message)
    }
}
