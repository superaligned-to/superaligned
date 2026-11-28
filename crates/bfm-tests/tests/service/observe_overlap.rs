#![recursion_limit = "256"]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bfm_core::access::{Access, GraphName};
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::service::MemoryService;
use bfm_store::port::StorageLike as _;
use bfm_store::postgres::{PostgresOptions, PostgresStorage, open_postgres_storage};
use bfm_store::registry::{AnyStateStore, bind_state_store, read_state};
use bfm_worker::agent::{Event, Session, ToolReply};
use bfm_worker::buffer::Role;
use bfm_worker::llm::{
    CompletionResult, LlmError, SessionRequest, Transport, TransportFuture, TransportRequest,
};
use bfm_worker::service::{ObserveRequest, Worker, WorkerDeps};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_postgres::NoTls;

#[derive(Clone, Copy)]
enum Hold {
    Sleep(Duration),
    Barrier(usize),
    Release,
}

struct Probe {
    hold: Hold,
    fail: AtomicBool,
    refuse: AtomicBool,
    entered: AtomicUsize,
    active: AtomicUsize,
    peak: AtomicUsize,
    release: Semaphore,
    prompts: Mutex<Vec<String>>,
}

impl Probe {
    fn new(hold: Hold) -> Arc<Self> {
        Arc::new(Self {
            hold,
            fail: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            entered: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            release: Semaphore::new(0),
            prompts: Mutex::new(Vec::new()),
        })
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

struct Fake(Arc<Probe>);

impl Transport for Fake {
    fn complete<'a>(
        &'a self,
        _req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("completions are not used")) })
    }

    fn session<'a>(
        &'a self,
        _req: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
        let p = Arc::clone(&self.0);
        Box::pin(async move {
            p.entered.fetch_add(1, Ordering::SeqCst);
            let now = p.active.fetch_add(1, Ordering::SeqCst) + 1;
            p.peak.fetch_max(now, Ordering::SeqCst);
            let sess = Held(Arc::clone(&p));
            match p.hold {
                Hold::Sleep(d) => tokio::time::sleep(d).await,
                Hold::Barrier(n) => {
                    let wait = async {
                        while p.entered.load(Ordering::SeqCst) < n {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(20), wait).await;
                }
                Hold::Release => {
                    if let Ok(permit) = p.release.acquire().await {
                        permit.forget();
                    }
                }
            }
            if p.refuse.load(Ordering::SeqCst) {
                return Err(LlmError::message(
                    "https://models.test/v1 refused the call: HTTP 401: no api key",
                ));
            }
            if p.fail.load(Ordering::SeqCst) {
                return Err(LlmError::message("model is down"));
            }
            Ok(Box::new(sess) as Box<dyn Session>)
        })
    }
}

struct Held(Arc<Probe>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Session for Held {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
        self.0
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(prompt);
        Box::pin(async { Ok(()) })
    }

    fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
        Box::pin(async { Ok(Event::Done) })
    }

    fn reply<'a>(
        &'a mut self,
        _id: &'a str,
        _res: ToolReply,
    ) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async { Ok(()) })
    }

    fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
        Box::pin(async {})
    }
}

type Svc = Worker<PostgresStorage>;

struct Fx {
    svc: Arc<Svc>,
    probe: Arc<Probe>,
    dir: bfm_tests::TempDir,
    url: String,
    schema: String,
    _binding: bfm_store::registry::StateBinding,
}

fn on_worker(fut: impl std::future::Future<Output = ()> + Send + 'static) {
    let rt = bfm_server::boot::runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(rt.spawn(fut))
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
}

async fn fixture(hold: Hold) -> Option<Fx> {
    static N: AtomicU64 = AtomicU64::new(0);
    let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("note: observe overlap skipped (set BFM_TEST_DATABASE_URL)");
        return None;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let schema = format!("test_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst));
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let dir = bfm_tests::temp_dir("memory-overlap-");
    let binding = bind_state_store(dir.path(), AnyStateStore::Postgres(store.state()), None);
    let raw = serde_json::from_str::<Value>(&format!(
        r#"{{"data_dir":"{}","embedding_api_key":"sk-test"}}"#,
        dir.path().display()
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let cfg =
        bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/nonexistent-home")
            .unwrap_or_else(|e| panic!("{e:?}"));
    let storage = Arc::new(store.storage());
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let probe = Probe::new(hold);
    let client = bfm_worker::llm::create_llm_client(bfm_worker::llm::LlmOptions {
        transport: Arc::new(Fake(Arc::clone(&probe))),
        max_in_flight: 64,
        max_queue: 64,
        models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
    });
    let deps = bfm_service::service::ServiceDeps::new(cfg, storage);
    let svc = Worker::new(
        Arc::new(MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))),
        WorkerDeps::new(Arc::new(client), bfm_server::local::origins()),
    );
    Some(Fx {
        svc: Arc::new(svc),
        probe,
        dir,
        url,
        schema,
        _binding: binding,
    })
}

async fn teardown(fx: Fx) {
    if let Ok((client, conn)) = tokio_postgres::connect(&fx.url, NoTls).await {
        tokio::spawn(conn);
        let _ = client
            .execute(&format!("drop schema if exists {} cascade", fx.schema), &[])
            .await;
    }
}

fn who() -> &'static Access {
    static ACCESS: std::sync::LazyLock<Access> =
        std::sync::LazyLock::new(|| Access::full(bfm_core::access::LOCAL));
    &ACCESS
}

fn alpha_graph() -> &'static GraphName {
    static GRAPH: std::sync::LazyLock<GraphName> =
        std::sync::LazyLock::new(|| GraphName::parse("alpha").unwrap_or_default());
    &GRAPH
}

fn turn(session: &str, content: &str, flush: bool) -> ObserveRequest {
    ObserveRequest {
        workspace: None,
        session_key: session.to_owned(),
        role: Role::User,
        content: content.to_owned(),
        flush,
        agent: None,
        observed_at: None,
        turn_id: None,
    }
}

async fn observe(svc: &Svc, req: ObserveRequest) -> Result<usize, bfm_service::fault::Fault> {
    svc.observe(
        who()
            .permit(alpha_graph())
            .unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
}

fn count(prompts: &[String], needle: &str) -> usize {
    prompts.iter().filter(|p| p.contains(needle)).count()
}

#[test]
fn more_sessions_than_pool_connections_extract_at_once() {
    on_worker(async {
        let Some(fx) = fixture(Hold::Barrier(16)).await else {
            return;
        };
        let tasks: Vec<_> = (0..16)
            .map(|i| {
                let svc = Arc::clone(&fx.svc);
                tokio::spawn(async move {
                    observe(
                        &svc,
                        turn(&format!("s{i}"), &format!("fact number {i}"), true),
                    )
                    .await
                })
            })
            .collect();

        let reached = async {
            while fx.probe.entered.load(Ordering::SeqCst) < 16 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        assert!(
            tokio::time::timeout(Duration::from_secs(15), reached)
                .await
                .is_ok(),
            "only {} of 16 extractions were in flight",
            fx.probe.entered.load(Ordering::SeqCst)
        );
        assert_eq!(fx.probe.peak.load(Ordering::SeqCst), 16);

        let probe_path = fx.dir.path().join("state").join("probe.json");
        assert!(
            tokio::time::timeout(Duration::from_secs(2), read_state(&probe_path))
                .await
                .is_ok(),
            "the pool was exhausted while extractions were in flight"
        );

        for t in tasks {
            assert!(matches!(t.await, Ok(Ok(_))));
        }
        teardown(fx).await;
    });
}

#[test]
fn batches_of_one_session_never_extract_concurrently() {
    on_worker(async {
        let Some(fx) = fixture(Hold::Sleep(Duration::from_millis(150))).await else {
            return;
        };
        let a = {
            let svc = Arc::clone(&fx.svc);
            tokio::spawn(async move { observe(&svc, turn("s", "first alpha", true)).await })
        };
        let b = {
            let svc = Arc::clone(&fx.svc);
            tokio::spawn(async move { observe(&svc, turn("s", "second beta", true)).await })
        };
        assert!(matches!(a.await, Ok(Ok(_))));
        assert!(matches!(b.await, Ok(Ok(_))));
        assert_eq!(fx.probe.peak.load(Ordering::SeqCst), 1);
        let prompts = fx.probe.prompts();
        assert!(count(&prompts, "first alpha") >= 1);
        assert!(count(&prompts, "second beta") >= 1);
        teardown(fx).await;
    });
}

#[test]
fn a_failed_extraction_keeps_the_earlier_turns_in_order() {
    on_worker(async {
        let Some(fx) = fixture(Hold::Sleep(Duration::ZERO)).await else {
            return;
        };
        assert_eq!(
            observe(&fx.svc, turn("s", "earlier gamma", false))
                .await
                .ok(),
            Some(0)
        );
        fx.probe.fail.store(true, Ordering::SeqCst);
        assert!(
            observe(&fx.svc, turn("s", "failing delta", true))
                .await
                .is_err()
        );
        fx.probe.fail.store(false, Ordering::SeqCst);
        assert!(
            observe(&fx.svc, turn("s", "failing delta", true))
                .await
                .is_ok()
        );

        let prompts = fx.probe.prompts();
        assert_eq!(prompts.len(), 1);
        let (g, d) = (
            prompts[0].find("earlier gamma"),
            prompts[0].find("failing delta"),
        );
        assert!(g.is_some() && d.is_some() && g < d, "turns out of order");
        assert_eq!(count(&prompts, "failing delta"), 1);
        teardown(fx).await;
    });
}

#[test]
fn a_refused_api_key_is_unavailable_and_leaks_no_provider_detail() {
    on_worker(async {
        let Some(fx) = fixture(Hold::Sleep(Duration::ZERO)).await else {
            return;
        };
        fx.probe.refuse.store(true, Ordering::SeqCst);
        let Err(fault) = observe(&fx.svc, turn("s", "needs a model", true)).await else {
            panic!("the turn was extracted without a model");
        };
        assert!(
            matches!(&fault, Fault::Service(e) if e.code == ServiceCode::Unavailable),
            "{fault:?}"
        );
        assert!(fault.message().contains("llm_api_key"));
        assert!(
            !fault.message().contains("models.test") && !fault.message().contains("no api key")
        );
        teardown(fx).await;
    });
}

#[test]
fn a_turn_arriving_mid_extraction_is_kept_and_extracted_once() {
    on_worker(async {
        let Some(fx) = fixture(Hold::Release).await else {
            return;
        };
        let first = {
            let svc = Arc::clone(&fx.svc);
            tokio::spawn(async move { observe(&svc, turn("s", "batch one epsilon", true)).await })
        };
        while fx.probe.entered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mid = tokio::time::timeout(
            Duration::from_secs(5),
            observe(&fx.svc, turn("s", "late zeta", false)),
        )
        .await;
        assert!(
            matches!(mid, Ok(Ok(0))),
            "a turn must not wait for the running extraction"
        );

        fx.probe.release.add_permits(2);
        assert!(matches!(first.await, Ok(Ok(_))));
        assert!(observe(&fx.svc, turn("s", "", true)).await.is_ok());

        let prompts = fx.probe.prompts();
        assert_eq!(prompts.len(), 2);
        assert_eq!(count(&prompts, "batch one epsilon"), 1);
        assert_eq!(count(&prompts, "late zeta"), 1);
        assert!(prompts[1].contains("late zeta") && !prompts[1].contains("batch one epsilon"));
        teardown(fx).await;
    });
}
