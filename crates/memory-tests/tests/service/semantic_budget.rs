#![allow(clippy::expect_used)]

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;
use memory_core::recall::Surface;
use memory_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter, MemoryWrite};
use memory_service::config::parse_config;
use memory_service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, OpenAiEmbeddingConfig, OpenAiEmbeddings,
    make_space,
};
use memory_service::env_compat::Env;
use memory_service::fault::Fault;
use memory_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use memory_service::service::{MemoryService, RecallIn, RecallOut, ServiceDeps};
use memory_service::vector_store::vector_store_for;
use memory_store::filesystem::FsStorage;
use memory_store::port::{MemoryPatch, StorageLike, StoreError};
use memory_tests::temp_dir;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

const AT: &str = "2026-06-01T00:00:00.000Z";
const LEXICAL: &str = "mem-00000001";
const NEIGHBOUR: &str = "mem-00000002";
const SEMANTIC: &str = "mem-00000003";
const FOREIGN: &str = "mem-00000004";
const FRESH: &str = "mem-00000005";

struct Silent;

impl Transport for Silent {
    fn complete<'a>(
        &'a self,
        _req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("recall must not require an LLM")) })
    }
}

struct Provider {
    base_url: String,
    delay_ms: Arc<AtomicU64>,
    failures_left: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        memory_tests::install_crypto_provider();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the bounded embedding fixture");
        let base_url = format!(
            "http://{}/v1",
            listener.local_addr().expect("fixture address")
        );
        let delay_ms = Arc::new(AtomicU64::new(0));
        let failures_left = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let state = (delay_ms.clone(), failures_left.clone(), calls.clone());
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let Ok((socket, _)) = accepted else { break };
                            let (delay, failures, calls) = state.clone();
                            connections.spawn(async move {
                                let handler = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                    let (delay, failures, calls) = (delay.clone(), failures.clone(), calls.clone());
                                    async move {
                                        assert_eq!(req.uri().path(), "/v1/embeddings");
                                        let body = req.into_body().collect().await.expect("read embedding request").to_bytes();
                                        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("embedding request JSON");
                                        assert_eq!(parsed["input"].as_array().expect("embedding inputs").len(), 1);
                                        calls.fetch_add(1, Ordering::SeqCst);
                                        tokio::time::sleep(Duration::from_millis(delay.load(Ordering::SeqCst))).await;
                                        let failed = failures.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
                                        let (status, body) = if failed {
                                            (503, r#"{"error":{"message":"temporarily unavailable"}}"#)
                                        } else {
                                            (200, r#"{"data":[{"index":0,"embedding":[1,0]}]}"#)
                                        };
                                        Ok::<_, Infallible>(hyper::Response::builder().status(status)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from_static(body.as_bytes())))
                                            .expect("fixture response"))
                                    }
                                });
                                let connection = hyper::server::conn::http1::Builder::new()
                                    .serve_connection(TokioIo::new(socket), handler);
                                let _ = tokio::time::timeout(Duration::from_secs(5), connection).await;
                            });
                        }
                        _ = connections.join_next(), if !connections.is_empty() => {}
                    }
                }
            }).await;
        });
        Self {
            base_url,
            delay_ms,
            failures_left,
            calls,
            task,
        }
    }

    fn embeddings(&self) -> Arc<dyn Embeddings> {
        self.embeddings_with_timeout(2_000)
    }

    fn embeddings_with_timeout(&self, timeout_ms: u64) -> Arc<dyn Embeddings> {
        Arc::new(
            OpenAiEmbeddings::new(OpenAiEmbeddingConfig {
                base_url: self.base_url.clone(),
                api_key: None,
                model: "budget-fixture".to_owned(),
                dimensions: Some(2),
                revision: None,
                batch_size: None,
                timeout_ms: Some(timeout_ms),
                max_retries: Some(2),
                client: None,
                data_dir: None,
            })
            .expect("configure the actual HTTP embedding driver"),
        )
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn access() -> AccessContext<'static> {
    static NAMESPACES: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec!["team".to_owned()]);
    AccessContext {
        token_id: "budget-reader",
        read_namespaces: &NAMESPACES,
        write_namespace: "team",
        capabilities: Capabilities::default(),
    }
}

fn memory(id: &str, ns: &str, text: &str, entity: &str) -> MemoryWrite {
    let mut frontmatter = MemoryFrontmatter::new(id, MemoryCategory::Fact, AT, AT, "test", ns);
    frontmatter.set("status", "active");
    frontmatter.set("entityRef", entity);
    MemoryWrite {
        frontmatter,
        content: text.to_owned(),
    }
}

async fn seed(storage: &impl StorageLike, dir: &Path) {
    for write in [
        memory(
            LEXICAL,
            "team",
            "the quartz gateway listens on port 7443",
            "svc-quartz",
        ),
        memory(
            NEIGHBOUR,
            "team",
            "escalations go to Priya between 09:00 and 17:00",
            "svc-quartz",
        ),
        memory(
            SEMANTIC,
            "team",
            "release coordination belongs to Sahana",
            "release",
        ),
        memory(
            FOREIGN,
            "archive",
            "quartz gateway and numbat invoice use SECRET-FOREIGN",
            "svc-quartz",
        ),
    ] {
        storage
            .write_memory(write)
            .await
            .expect("seed real scoped memories");
    }
    let space = make_space("budget-fixture", 2.0, None).expect("fixture vector space");
    vector_store_for(dir, "team", &space)
        .upsert(&[(
            SEMANTIC.to_owned(),
            "release coordination belongs to Sahana".to_owned(),
            vec![1.0, 0.0],
        )])
        .await
        .expect("store a genuine semantic candidate vector");
}

async fn service<S: StorageLike + 'static>(
    dir: &Path,
    storage: Arc<S>,
    embeddings: Arc<dyn Embeddings>,
) -> MemoryService<S> {
    storage
        .ensure_directories()
        .await
        .expect("initialize memory storage");
    let raw = JsonValue::from_json_str(&serde_json::json!({
        "data_dir": dir.to_string_lossy(), "storage_driver": "filesystem", "listen_address": "127.0.0.1",
        "namespaces": [{"name": "team"}, {"name": "archive"}]
    }).to_string()).expect("service config JSON");
    let cfg = parse_config(&raw, &Env::new(), "/nonexistent-home").expect("service config");
    let client = create_llm_client(LlmOptions {
        transport: Arc::new(Silent),
        max_in_flight: 1,
        max_queue: 1,
        models: Box::new(|| ("none".to_owned(), "none".to_owned())),
    });
    let mut deps = ServiceDeps::new(cfg, storage, Arc::new(client));
    deps.embeddings = Some(embeddings);
    MemoryService::open(deps)
        .await
        .expect("open real memory service")
}

fn request(prompt: &str, budget: Option<f64>) -> RecallIn {
    let mut req = RecallIn::new(prompt);
    req.semantic_budget_ms = budget.map(JsonValue::Number);
    req.overrides.trace = true;
    req.overrides.max_hops = Some(2.0);
    req.overrides.beam_width = Some(10.0);
    req.overrides.min_score = Some(0.0);
    req.overrides.budget_tokens = Some(2_000.0);
    req
}

fn assert_lexical_graph(out: &RecallOut) {
    assert!(
        out.result.degraded,
        "an unfinished embedding must be reported truthfully"
    );
    assert!(
        out.result
            .degraded_reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())
    );
    let trace = out.result.trace.as_ref().expect("requested recall trace");
    assert!(trace.lexical.iter().any(|hit| hit.id == LEXICAL));
    assert!(trace.vector.is_empty(), "no invented semantic results");
    assert!(
        trace.walk.iter().any(|hit| hit.id == NEIGHBOUR),
        "real graph expansion must survive degradation"
    );
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == LEXICAL)
    );
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == NEIGHBOUR)
    );
    assert!(
        !out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == FOREIGN)
    );
    assert!(!out.result.context.contains("SECRET-FOREIGN"));
}

#[tokio::test]
async fn slow_http_embeddings_degrade_to_current_scoped_lexical_graph_without_retry() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-slow-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    svc.recall(&access(), &request("quartz gateway", Some(2_000.0)))
        .await
        .expect("warm current projection");
    provider.delay_ms.store(1_500, Ordering::SeqCst);
    let before = provider.calls.load(Ordering::SeqCst);
    let started = Instant::now();
    let out = svc
        .recall(&access(), &request("quartz gateway", Some(150.0)))
        .await
        .expect("degraded recall succeeds");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "do not wait for the configured provider timeout"
    );
    assert_lexical_graph(&out);
    assert_eq!(provider.calls.load(Ordering::SeqCst) - before, 1);

    storage
        .write_memory(memory(
            FRESH,
            "team",
            "the numbat invoice schema migrated to version 7",
            "billing",
        ))
        .await
        .expect("add a memory after the previous recall");
    let fresh = svc
        .recall(&access(), &request("numbat invoice", Some(150.0)))
        .await
        .expect("new query recomputes fresh degraded results");
    assert!(fresh.result.degraded);
    let trace = fresh.result.trace.as_ref().expect("fresh trace");
    assert!(trace.lexical.iter().any(|hit| hit.id == FRESH));
    assert!(
        !trace
            .lexical
            .iter()
            .any(|hit| hit.id == LEXICAL || hit.id == FOREIGN)
    );
    assert!(
        fresh
            .result
            .included_memories
            .iter()
            .any(|memory| memory.id == FRESH)
    );
    assert!(
        !fresh
            .result
            .included_memories
            .iter()
            .any(|memory| memory.id == LEXICAL || memory.id == FOREIGN)
    );
    assert!(!fresh.result.context.contains("SECRET-FOREIGN"));
    assert_eq!(provider.calls.load(Ordering::SeqCst) - before, 2);
}

#[tokio::test]
async fn healthy_budgeted_http_embedding_retains_real_semantic_candidates() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-healthy-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    let out = svc
        .recall(
            &access(),
            &request("who handles shipment planning", Some(2_000.0)),
        )
        .await
        .expect("healthy budgeted semantic recall");
    assert!(!out.result.degraded);
    let trace = out.result.trace.as_ref().expect("semantic recall trace");
    assert!(trace.vector.iter().any(|hit| hit.id == SEMANTIC));
    assert!(!trace.lexical.iter().any(|hit| hit.id == SEMANTIC));
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == SEMANTIC)
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn explicit_budget_disables_retries_but_absence_keeps_configured_retries() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-retries-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    provider.failures_left.store(1, Ordering::SeqCst);
    let out = svc
        .recall(&access(), &request("quartz gateway", Some(2_000.0)))
        .await
        .expect("budgeted provider failure degrades");
    assert_lexical_graph(&out);
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "retryable HTTP status gets only one budgeted attempt"
    );

    provider.failures_left.store(1, Ordering::SeqCst);
    let normal = svc
        .recall(&access(), &request("quartz gateway", None))
        .await
        .expect("ordinary recall retains retry behavior");
    assert!(!normal.result.degraded);
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        3,
        "unbudgeted HTTP call retries and succeeds"
    );
}

#[tokio::test]
async fn budget_never_extends_the_configured_timeout_and_absence_keeps_timeout_retries() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-timeout-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(
        dir.path(),
        storage.clone(),
        provider.embeddings_with_timeout(50),
    )
    .await;
    seed(storage.as_ref(), dir.path()).await;
    svc.recall(&access(), &request("quartz gateway", Some(2_000.0)))
        .await
        .expect("warm projection before timeout measurement");
    provider.delay_ms.store(500, Ordering::SeqCst);
    let before = provider.calls.load(Ordering::SeqCst);
    let started = Instant::now();
    let budgeted = svc
        .recall(&access(), &request("quartz gateway", Some(2_000.0)))
        .await
        .expect("the configured shorter timeout still degrades");
    assert_lexical_graph(&budgeted);
    assert!(started.elapsed() < Duration::from_millis(400));
    assert_eq!(provider.calls.load(Ordering::SeqCst) - before, 1);

    let normal = svc
        .recall(&access(), &request("quartz gateway", None))
        .await
        .expect("unbudgeted configured timeouts retain retries");
    assert_lexical_graph(&normal);
    assert_eq!(provider.calls.load(Ordering::SeqCst) - before, 4);
}

#[tokio::test]
async fn invalid_raw_budgets_are_refused_at_entry_before_scope_resolution_or_embedding() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-validation-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage, provider.embeddings()).await;
    for value in [
        JsonValue::Null,
        JsonValue::Bool(true),
        JsonValue::String("100".to_owned()),
        JsonValue::Array(vec![]),
        JsonValue::Object(vec![]),
        JsonValue::Number(0.0),
        JsonValue::Number(-1.0),
        JsonValue::Number(1.5),
        JsonValue::Number(30_001.0),
        JsonValue::Number(f64::NAN),
        JsonValue::Number(f64::INFINITY),
        JsonValue::Number(f64::NEG_INFINITY),
    ] {
        let mut req = request("quartz gateway", None);
        req.semantic_budget_ms = Some(value.clone());
        let error = svc
            .recall(&access(), &req)
            .await
            .expect_err("invalid raw semantic budget must not be ignored");
        assert_eq!(
            error,
            Fault::bad_request("semanticBudgetMs must be an integer from 1 to 30000"),
            "{value:?}",
        );
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(RecallIn::new("quartz gateway").semantic_budget_ms.is_none());
    for value in [1.0, 30_000.0] {
        svc.recall(&access(), &request("quartz gateway", Some(value)))
            .await
            .expect("inclusive valid semantic budget boundary");
    }
}

// A real filesystem backend with latency only on projection reads. All memory
// data and mutations still pass through the shipped storage implementation.
struct SlowProjection {
    inner: FsStorage,
    delay_ms: u64,
}

impl StorageLike for SlowProjection {
    async fn ensure_directories(&self) -> Result<(), StoreError> {
        self.inner.ensure_directories().await
    }
    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        self.inner.write_memory(write).await
    }
    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.get_memory_by_id(id, namespace).await
    }
    async fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.read_memory_by_locator(locator).await
    }
    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        self.inner.read_all_memories(namespace).await
    }
    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.update_memory(id, patch, clear).await
    }
    async fn record_access(&self, id: &str, at: &str) -> Result<(), StoreError> {
        self.inner.record_access(id, at).await
    }
    async fn record_recurrence(&self, id: &str, at: &str) -> Result<(), StoreError> {
        self.inner.record_recurrence(id, at).await
    }
    async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
        self.inner.remove_memory_file(locator).await
    }
    async fn invalidate_memory(&self, id: &str) -> Result<(), StoreError> {
        self.inner.invalidate_memory(id).await
    }
    fn invalidate_cache(&self) {
        self.inner.invalidate_cache();
    }
}

#[tokio::test]
async fn projection_setup_past_the_budget_degrades_even_when_the_overlapped_embedding_finished() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-budget-projection-");
    let storage = Arc::new(SlowProjection {
        inner: FsStorage::new(dir.path()),
        delay_ms: 120,
    });
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    let out = svc
        .recall(&access(), &request("quartz gateway", Some(30.0)))
        .await
        .expect("setup exhaustion degrades instead of skipping memory");
    assert_lexical_graph(&out);
    assert!(
        provider.calls.load(Ordering::SeqCst) <= 1,
        "the query embeds at most once, alongside the projection"
    );
}

struct SlowCustom {
    calls: AtomicUsize,
}

impl Embeddings for SlowCustom {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        make_space("budget-fixture", 2.0, None)
            .map_err(|error| EmbeddingError::rejected(error.message))
    }
    fn embed<'a>(
        &'a self,
        _texts: &'a [String],
        opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(opts.max_retries, Some(0));
        assert!(opts.timeout_ms.is_some_and(|ms| ms > 0 && ms <= 150));
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            Ok(vec![vec![1.0, 0.0]])
        })
    }
}

#[tokio::test]
async fn outer_semantic_deadline_bounds_custom_providers_that_ignore_timeout_options() {
    let dir = temp_dir("memory-semantic-budget-custom-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let embeddings = Arc::new(SlowCustom {
        calls: AtomicUsize::new(0),
    });
    let svc = service(dir.path(), storage.clone(), embeddings.clone()).await;
    seed(storage.as_ref(), dir.path()).await;
    let started = Instant::now();
    let out = svc
        .recall(&access(), &request("quartz gateway", Some(150.0)))
        .await
        .expect("outer deadline provides truthful degraded recall");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_lexical_graph(&out);
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_cold_service_answers_lexical_graph_until_warmed_then_semantic() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-semantic-warm-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    svc.begin_warm();
    let before = provider.calls.load(Ordering::SeqCst);
    let cold = svc
        .recall(&access(), &request("quartz gateway", None))
        .await
        .expect("cold recall succeeds");
    assert_lexical_graph(&cold);
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        before,
        "a cold service does not embed the query"
    );
    let laps = svc.warm(&["team".to_owned()]).await;
    assert_eq!(
        laps.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["projection", "vectors"]
    );
    assert!(!svc.is_warming());
    let warm = svc
        .recall(&access(), &request("quartz gateway", None))
        .await
        .expect("warm recall succeeds");
    assert!(!warm.result.degraded, "{:?}", warm.result.degraded_reason);
    let trace = warm.result.trace.as_ref().expect("requested recall trace");
    assert!(trace.vector.iter().any(|hit| hit.id == SEMANTIC));
}

async fn restore_semantic_vector(dir: &Path, vector: Vec<f64>) {
    let space = make_space("budget-fixture", 2.0, None).expect("fixture vector space");
    vector_store_for(dir, "team", &space)
        .upsert(&[(
            SEMANTIC.to_owned(),
            "release coordination belongs to Sahana".to_owned(),
            vector,
        )])
        .await
        .expect("store the candidate vector");
}

fn on(surface: Option<Surface>) -> RecallIn {
    let mut req = request("quartz gateway", None);
    req.surface = surface;
    req
}

#[tokio::test]
async fn a_prompt_with_no_close_memory_injects_nothing_on_the_prompt_surfaces() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-prompt-floor-far-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    restore_semantic_vector(dir.path(), vec![0.3, 0.9539]).await;
    svc.begin_warm();
    svc.warm(&["team".to_owned()]).await;
    for surface in [Surface::Hook, Surface::Aclp] {
        let out = svc
            .recall(&access(), &on(Some(surface)))
            .await
            .expect("prompt-time recall succeeds");
        let (similarity, floor) = out.abstained.expect("nothing close enough to inject");
        assert!(similarity < floor, "{similarity} vs {floor}");
        assert!((floor - 0.65).abs() < 1e-9);
        assert!(out.result.context.is_empty());
        assert!(out.result.included_memories.is_empty());
        assert!(out.to_json().get("abstained").is_some());
    }
    for surface in [Some(Surface::Mcp), None] {
        let out = svc
            .recall(&access(), &on(surface))
            .await
            .expect("explicit recall succeeds");
        assert!(out.abstained.is_none());
        assert!(!out.result.included_memories.is_empty());
        assert!(out.to_json().get("abstained").is_none());
    }
}

#[tokio::test]
async fn a_prompt_with_a_close_memory_still_gets_context() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-prompt-floor-near-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    svc.begin_warm();
    svc.warm(&["team".to_owned()]).await;
    let out = svc
        .recall(&access(), &on(Some(Surface::Aclp)))
        .await
        .expect("prompt-time recall succeeds");
    assert!(out.abstained.is_none());
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == SEMANTIC)
    );
}

#[tokio::test]
async fn a_recall_without_vector_evidence_never_abstains() {
    let provider = Provider::start().await;
    let dir = temp_dir("memory-prompt-floor-cold-");
    let storage = Arc::new(FsStorage::new(dir.path()));
    let svc = service(dir.path(), storage.clone(), provider.embeddings()).await;
    seed(storage.as_ref(), dir.path()).await;
    restore_semantic_vector(dir.path(), vec![0.3, 0.9539]).await;
    svc.begin_warm();
    let out = svc
        .recall(&access(), &on(Some(Surface::Hook)))
        .await
        .expect("cold recall succeeds");
    assert!(out.abstained.is_none());
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|memory| memory.id == LEXICAL)
    );
}
