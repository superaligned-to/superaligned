use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;
use memory_core::recall::Surface;
use memory_service::config::{Config, parse_config};
use memory_service::decide::rerank::RerankCfg;
use memory_service::decide::{
    Answer, DecideError, DecideFuture, Decision, DecisionCaps, DecisionModel, DecisionRequest, jev,
};
use memory_service::env_compat::Env;
use memory_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use memory_service::recall_journal::read_recall_journal;
use memory_service::service::{MemoryService, RecallIn, RecallOut, ServiceDeps, WriteRequest};
use memory_store::filesystem::{FS_STORAGE_FACTORY, FsStorage};
use memory_store::port::{StorageFactory as _, StorageLike as _};
use memory_tests::temp_dir;
use serde_json::json;

struct Silent;

impl Transport for Silent {
    fn complete<'a>(
        &'a self,
        _req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async {
            Ok(CompletionResult {
                content: "{}".to_owned(),
                usage: None,
            })
        })
    }
}

struct Picky {
    word: &'static str,
    delay_ms: u64,
    calls: AtomicUsize,
    max_questions: usize,
    last: Mutex<String>,
}

fn yes_refs(state: &str, word: &str) -> Vec<String> {
    state
        .split("<memory ref=\"")
        .skip(1)
        .filter_map(|chunk| {
            let (r, rest) = chunk.split_once('"')?;
            let body = rest.split("</memory>").next()?;
            body.contains(word).then(|| r.to_owned())
        })
        .collect()
}

impl DecisionModel for Picky {
    fn caps(&self) -> DecisionCaps {
        DecisionCaps {
            max_questions: self.max_questions,
            ..jev::CAPS
        }
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> DecideFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        req.state
            .clone_into(&mut self.last.lock().unwrap_or_else(|p| p.into_inner()));
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            let yes = yes_refs(&req.state, self.word);
            Ok::<_, DecideError>(Decision {
                model: "picky-1".to_owned(),
                answers: req
                    .questions
                    .iter()
                    .map(|q| Answer::Probability {
                        p: if yes.iter().any(|r| r == q.name()) {
                            0.9
                        } else {
                            0.1
                        },
                    })
                    .collect(),
                usage: None,
            })
        })
    }
}

fn cfg_of(dir: &Path) -> Config {
    let raw = JsonValue::from_json_str(
        &json!({"data_dir": dir.to_string_lossy(), "storage_driver": "filesystem", "listen_address": "127.0.0.1", "namespaces": [{"name": "alpha"}]})
            .to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"))
}

struct Access {
    token_id: String,
    read_namespaces: Vec<String>,
}

impl Access {
    fn new(token_id: &str) -> Self {
        Self {
            token_id: token_id.to_owned(),
            read_namespaces: vec!["alpha".to_owned()],
        }
    }

    fn context(&self) -> AccessContext<'_> {
        AccessContext {
            token_id: &self.token_id,
            read_namespaces: &self.read_namespaces,
            write_namespace: "alpha",
            capabilities: Capabilities::default(),
        }
    }
}

async fn service(
    dir: &Path,
    model: Option<Arc<dyn DecisionModel>>,
    rerank: Option<RerankCfg>,
) -> MemoryService<FsStorage> {
    let storage = Arc::new(FS_STORAGE_FACTORY.create(dir));
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let client = create_llm_client(LlmOptions {
        transport: Arc::new(Silent),
        max_in_flight: 1,
        max_queue: 1,
        models: Box::new(|| ("f".to_owned(), "d".to_owned())),
    });
    let mut deps = ServiceDeps::new(cfg_of(dir), storage, Arc::new(client));
    deps.decision = model;
    deps.rerank = rerank;
    MemoryService::open(deps)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

const FACTS: [&str; 6] = [
    "the staging api answers on port 3000",
    "the staging api stores rows in postgres",
    "the staging api logs to stdout",
    "the staging api runs behind nginx",
    "the staging api deploys from main",
    "the staging api is owned by the platform team",
];

async fn seed(svc: &MemoryService<FsStorage>) {
    let access = Access::new("agent-1");
    for f in FACTS {
        let w = WriteRequest::new(f, "fact");
        svc.write(&access.context(), &w)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message()));
    }
}

async fn recall_of(svc: &MemoryService<FsStorage>, prompt: &str, s: Option<Surface>) -> RecallOut {
    let access = Access::new("agent-1");
    let mut req = RecallIn::new(prompt);
    req.session_key = Some(JsonValue::String("s1".to_owned()));
    req.surface = s;
    svc.recall(&access.context(), &req)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()))
}

fn ids(out: &RecallOut) -> Vec<String> {
    out.result
        .included_memories
        .iter()
        .map(|m| m.id.clone())
        .collect()
}

const PROMPT: &str = "where does the staging api keep its data";

#[tokio::test]
async fn the_flag_off_never_calls_the_model_and_recall_is_unchanged() {
    let dir = temp_dir("memory-svc-rerank-off-");
    let picky = Arc::new(Picky {
        word: "postgres",
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        max_questions: jev::CAPS.max_questions,
        last: Mutex::default(),
    });
    let svc = service(dir.path(), Some(picky.clone()), None).await;
    seed(&svc).await;
    let hook = recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    let bare = recall_of(&svc, PROMPT, None).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        hook.to_json().to_json_string(),
        bare.to_json().to_json_string()
    );
    assert!(svc.drain_records(Duration::from_secs(5)).await);
    let journal = read_recall_journal(dir.path(), "alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(journal.iter().all(|e| e.rerank.is_none()));
}

#[tokio::test]
async fn the_model_narrows_the_pack_above_the_floor_and_is_journaled() {
    let dir = temp_dir("memory-svc-rerank-on-");
    let picky = Arc::new(Picky {
        word: "postgres",
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        max_questions: jev::CAPS.max_questions,
        last: Mutex::default(),
    });
    let cfg = RerankCfg {
        deadline_ms: 2000,
        floor: 1,
    };
    let svc = service(dir.path(), Some(picky.clone()), Some(cfg)).await;
    seed(&svc).await;
    let base = recall_of(&svc, PROMPT, None).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 0);
    assert_eq!(ids(&base).len(), FACTS.len());

    let ranked: Vec<String> = base
        .result
        .trace
        .as_ref()
        .map(|t| t.ranked.iter().map(|s| s.id.clone()).collect())
        .unwrap_or_default();
    let out = recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 1);
    let kept = ids(&out);
    assert!(kept.contains(&ranked[0]), "the floor keeps the top hit");
    assert!(kept.len() <= 2, "{kept:?}");
    assert!(out.result.context.contains("postgres"));
    let shown = FACTS
        .iter()
        .filter(|f| out.result.context.contains(*f))
        .count();
    assert!(shown <= 2, "{}", out.result.context);

    assert!(svc.drain_records(Duration::from_secs(5)).await);
    let journal = read_recall_journal(dir.path(), "alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let rec = journal[0]
        .rerank
        .as_ref()
        .unwrap_or_else(|| panic!("no rerank record"));
    assert_eq!(rec.outcome, "applied");
    assert_eq!(rec.provider, "none");
    assert_eq!(rec.model.as_deref(), Some("picky-1"));
    assert_eq!(rec.probs.len(), FACTS.len());
    assert_eq!(rec.kept, kept.len());
    assert!(rec.probs.iter().filter(|p| p.p == Some(0.9)).count() == 1);
    assert!(journal[1].rerank.is_none());

    recall_of(
        &svc,
        "<task-notification>done</task-notification>",
        Some(Surface::Hook),
    )
    .await;
    recall_of(&svc, PROMPT, Some(Surface::Mcp)).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 1);
    let aclp = recall_of(&svc, PROMPT, Some(Surface::Aclp)).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 2);
    assert!(ids(&aclp).len() <= 2, "{:?}", ids(&aclp));
}

#[tokio::test]
async fn a_stalled_model_falls_back_to_the_deterministic_pack_within_the_deadline() {
    let dir = temp_dir("memory-svc-rerank-slow-");
    let slow = Arc::new(Picky {
        word: "postgres",
        delay_ms: 5000,
        calls: AtomicUsize::new(0),
        max_questions: jev::CAPS.max_questions,
        last: Mutex::default(),
    });
    let cfg = RerankCfg {
        deadline_ms: 100,
        floor: 1,
    };
    let svc = service(dir.path(), Some(slow.clone()), Some(cfg)).await;
    seed(&svc).await;
    let base = recall_of(&svc, PROMPT, None).await;
    let t = Instant::now();
    let out = recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    assert!(
        t.elapsed() < Duration::from_millis(3000),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        out.to_json().to_json_string(),
        base.to_json().to_json_string()
    );
    assert!(svc.drain_records(Duration::from_secs(5)).await);
    let journal = read_recall_journal(dir.path(), "alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let rec = journal[0]
        .rerank
        .as_ref()
        .unwrap_or_else(|| panic!("no rerank record"));
    assert_eq!(rec.outcome, "timeout");
    assert!(rec.probs.is_empty());
    assert!(rec.latency_ms < 1000.0, "{}", rec.latency_ms);
}

#[tokio::test]
async fn candidates_past_the_judged_cap_stay_in_the_pack() {
    let dir = temp_dir("memory-svc-rerank-cap-");
    let picky = Arc::new(Picky {
        word: "nothing matches this",
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        max_questions: 2,
        last: Mutex::default(),
    });
    let cfg = RerankCfg {
        deadline_ms: 2000,
        floor: 1,
    };
    let svc = service(dir.path(), Some(picky.clone()), Some(cfg)).await;
    seed(&svc).await;
    let base = recall_of(&svc, PROMPT, None).await;
    let ranked: Vec<String> = base
        .result
        .trace
        .as_ref()
        .map(|t| t.ranked.iter().map(|s| s.id.clone()).collect())
        .unwrap_or_default();
    let out = recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    assert_eq!(picky.calls.load(Ordering::SeqCst), 1);
    let kept = ids(&out);
    assert!(!kept.contains(&ranked[1]), "{kept:?}");
    assert_eq!(kept.len(), FACTS.len() - 1, "{kept:?}");
}

#[tokio::test]
async fn session_history_stays_with_the_token_that_sent_it() {
    let dir = temp_dir("memory-svc-rerank-recent-");
    let picky = Arc::new(Picky {
        word: "postgres",
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        max_questions: jev::CAPS.max_questions,
        last: Mutex::default(),
    });
    let cfg = RerankCfg {
        deadline_ms: 2000,
        floor: 1,
    };
    let svc = service(dir.path(), Some(picky.clone()), Some(cfg)).await;
    seed(&svc).await;
    let mut req = RecallIn::new("which port does the staging api answer on");
    req.session_key = Some(JsonValue::String("s1".to_owned()));
    req.surface = Some(Surface::Hook);
    let agent = Access::new("agent-2");
    svc.recall(&agent.context(), &req)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    let last = picky.last.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert!(!last.contains("which port"), "{last}");
    recall_of(&svc, PROMPT, Some(Surface::Hook)).await;
    let last = picky.last.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert!(
        last.contains(&format!("<user>\n{PROMPT}\n</user>")),
        "{last}"
    );
}
