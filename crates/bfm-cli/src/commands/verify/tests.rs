#![allow(clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bfm_core::compat::Env;
use bfm_service::config::parse_config;
use bfm_service::embeddings::{EmbeddingError, EmbeddingSpace};
use bfm_service::llm::cli::Readiness;
use bfm_service::llm::codex::LoginStatus;
use bfm_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};

use super::*;

type Log = Arc<Mutex<Vec<String>>>;

const FACTS: &str = r#"{"facts":[{"text":"standup is at 10am on Tuesdays"}]}"#;

struct Stub {
    log: Log,
    now: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    answer: Result<String, String>,
}

impl Transport for Stub {
    fn complete<'a>(
        &'a self,
        req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            if let Ok(mut l) = self.log.lock() {
                l.push(format!("text:{}", req.model));
            }
            tokio::task::yield_now().await;
            self.now.fetch_sub(1, Ordering::SeqCst);
            match &self.answer {
                Ok(c) => Ok(CompletionResult {
                    content: c.clone(),
                    usage: None,
                }),
                Err(m) => Err(LlmError::message(m.clone())),
            }
        })
    }
}

struct Rig {
    log: Log,
    peak: Arc<AtomicUsize>,
    answer: Result<String, String>,
}

impl Rig {
    fn new(answer: Result<&str, &str>) -> Self {
        Self {
            log: Log::default(),
            peak: Arc::default(),
            answer: answer.map(str::to_owned).map_err(str::to_owned),
        }
    }

    fn client(&self) -> impl Fn(&Config) -> Result<LlmClient, String> + Send + Sync + use<> {
        let (log, peak, answer) = (self.log.clone(), self.peak.clone(), self.answer.clone());
        let now: Arc<AtomicUsize> = Arc::default();
        move |c: &Config| {
            let m = c.model_fast.clone();
            Ok(create_llm_client(LlmOptions {
                transport: Arc::new(Stub {
                    log: log.clone(),
                    now: now.clone(),
                    peak: peak.clone(),
                    answer: answer.clone(),
                }),
                max_in_flight: 2,
                max_queue: 8,
                models: Box::new(move || (m.clone(), m.clone())),
            }))
        }
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().map(|l| l.clone()).unwrap_or_default()
    }
}

struct Emb(Vec<f64>);

impl Embeddings for Emb {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Err(EmbeddingError::rejected("unused"))
    }

    fn embed<'a>(
        &'a self,
        _texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let v = self.0.clone();
        Box::pin(async move { Ok(vec![v]) })
    }
}

fn cfg(extra: &str) -> Config {
    let driver = if extra.contains("embedding_driver") {
        ""
    } else {
        "embedding_driver = \"none\"\n"
    };
    let raw = format!(
        "data_dir = \"/tmp/nm-verify-none\"\nllm_api_key = \"k\"\n{driver}model_fast = \"m-a\"\nmodel_deep = \"m-a\"\n{extra}"
    );
    let v = bfm_core::toml_json::parse(&raw).unwrap_or(JsonValue::Null);
    match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    }
}

async fn tools_ok() -> super::super::test_http::Stub {
    super::super::test_http::serve(|_| {
        (
            200,
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"a","function":{"name":"ping","arguments":"{}"}}]}}]}"#
                .to_owned(),
        )
    })
    .await
}

async fn go(c: &Config, rig: &Rig, emb: Option<&dyn Embeddings>) -> Run {
    let opts = DoctorOpts::default();
    let client = rig.client();
    let deps = Deps {
        opts: &opts,
        client: &client,
        emb,
    };
    run(c, items(c), false, &deps).await
}

fn failed(r: &Run) -> (Kind, String) {
    match r.res.first() {
        Some(Outcome::Failed { kind, detail, fix }) => {
            assert!(!fix.is_empty());
            (*kind, detail.clone())
        }
        o => panic!("{o:?}"),
    }
}

#[tokio::test]
async fn jobs_sharing_a_route_make_one_text_call_and_one_tools_call() {
    let stub = tools_ok().await;
    let c = cfg(&format!("llm_base_url = \"{}\"\n", stub.url));
    let rig = Rig::new(Ok(FACTS));
    let r = go(&c, &rig, None).await;
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.items[0].jobs, vec!["extraction", "judge"]);
    assert!(matches!(r.res[0], Outcome::Verified(_)), "{:?}", r.res);
    assert_eq!(rig.calls(), vec!["text:m-a"]);
    assert_eq!(stub.requests().len(), 1);
}

#[tokio::test]
async fn different_routes_make_sequential_calls() {
    let stub = tools_ok().await;
    let c = cfg(&format!(
        "llm_base_url = \"{}\"\njudge_model = \"j1\"\n",
        stub.url
    ));
    let rig = Rig::new(Ok(FACTS));
    let r = go(&c, &rig, None).await;
    assert_eq!(r.items.len(), 2);
    assert_eq!(rig.calls(), vec!["text:m-a", "text:j1"]);
    assert_eq!(rig.peak.load(Ordering::SeqCst), 1);
    assert!(!r.failed(), "{:?}", r.res);
}

#[tokio::test]
async fn the_embedding_route_makes_one_call_of_its_own() {
    let stub = tools_ok().await;
    let c = cfg(&format!(
        "llm_base_url = \"{}\"\nembedding_driver = \"openai-compatible\"\nembedding_base_url = \"http://127.0.0.1:1/v1\"\nembedding_model = \"e1\"\nembedding_dimensions = 4\n",
        stub.url
    ));
    let rig = Rig::new(Ok(FACTS));
    let emb = Emb(vec![0.1; 4]);
    let r = go(&c, &rig, Some(&emb)).await;
    assert_eq!(r.items.len(), 2);
    assert_eq!(r.res[1], Outcome::Verified("4 dimensions".to_owned()));
    assert_eq!(rig.calls().len(), 1);
}

#[tokio::test]
async fn a_dimension_mismatch_is_incompatible() {
    let c = cfg(
        "embedding_driver = \"openai-compatible\"\nembedding_base_url = \"http://127.0.0.1:1/v1\"\nembedding_model = \"e1\"\nembedding_dimensions = 1536\nllm_provider = \"codex\"\n",
    );
    let rig = Rig::new(Ok(FACTS));
    let emb = Emb(vec![0.1; 768]);
    let opts = DoctorOpts::default();
    let client = rig.client();
    let deps = Deps {
        opts: &opts,
        client: &client,
        emb: Some(&emb),
    };
    let its: Vec<Item> = items(&c)
        .into_iter()
        .filter(|i| i.jobs == ["embeddings"])
        .collect();
    let r = run(&c, its, false, &deps).await;
    let (k, d) = failed(&r);
    assert_eq!(k, Kind::Incompatible);
    assert!(d.contains("768") && d.contains("1536"), "{d}");
    assert!(rig.calls().is_empty());
}

#[tokio::test]
async fn failures_are_classified() {
    let cases = [
        ("HTTP 401: invalid api key", Kind::Credentials),
        (
            "error sending request: tcp connect error: Connection refused (os error 61)",
            Kind::Unavailable,
        ),
        ("HTTP 404: the model `x` does not exist", Kind::Config),
        ("HTTP 429: too many requests", Kind::Throttled),
    ];
    for (msg, want) in cases {
        let c = cfg("llm_provider = \"codex\"\n");
        let rig = Rig::new(Err(msg));
        let opts = DoctorOpts::default();
        let client = rig.client();
        let deps = Deps {
            opts: &opts,
            client: &client,
            emb: None,
        };
        let its: Vec<Item> = items(&c)
            .into_iter()
            .map(|mut i| {
                i.jobs = vec!["judge"];
                i
            })
            .collect();
        let r = run(&c, its, false, &deps).await;
        assert_eq!(failed(&r).0, want, "{msg}");
    }
}

#[tokio::test]
async fn prose_to_the_json_task_is_incompatible() {
    let c = cfg("llm_provider = \"codex\"\njudge_provider = \"codex\"\n");
    let rig = Rig::new(Ok("Sure! The standup is at 10am."));
    let opts = DoctorOpts::default();
    let client = rig.client();
    let deps = Deps {
        opts: &opts,
        client: &client,
        emb: None,
    };
    let its: Vec<Item> = items(&c)
        .into_iter()
        .map(|mut i| {
            i.jobs = vec!["judge"];
            i
        })
        .collect();
    let r = run(&c, its, false, &deps).await;
    assert_eq!(failed(&r).0, Kind::Incompatible);
}

#[tokio::test]
async fn a_token_in_a_provider_error_never_reaches_the_output() {
    let token = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
    let c = cfg("llm_provider = \"codex\"\n");
    let rig = Rig::new(Err(&format!("HTTP 401: bad key {token}")));
    let r = go(&c, &rig, None).await;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    r.report(&mut out, &mut err);
    let text = format!("{out:?}{err:?}");
    assert!(!text.contains(token), "{text}");
    assert!(text.contains("failed (credentials)"), "{text}");
}

#[tokio::test]
async fn a_cli_provider_cannot_serve_extraction_and_makes_no_call() {
    let c = cfg("llm_provider = \"claude\"\n");
    let rig = Rig::new(Ok(FACTS));
    let r = go(&c, &rig, None).await;
    assert_eq!(failed(&r).0, Kind::Incompatible);
    assert!(rig.calls().is_empty());
}

#[tokio::test]
async fn the_disclosure_names_destination_billing_and_makes_no_call() {
    let rig = Rig::new(Ok(FACTS));
    let c = cfg("");
    let opts = DoctorOpts::default();
    let lines = disclose(&c, &items(&c), false, &opts).await;
    let text = lines.join("\n");
    assert!(
        text.contains("2 calls to m-a, remote (api.openai.com), billing: API key"),
        "{text}"
    );
    assert_eq!(lines.last().map(String::as_str), Some(NO_DATA));

    let c = cfg("llm_base_url = \"http://127.0.0.1:9/v1\"\n");
    let text = disclose(&c, &items(&c), true, &opts).await.join("\n");
    assert!(text.contains("local (127.0.0.1), billing: none"), "{text}");
    assert!(text.contains("rate sample: 5 extra calls"), "{text}");

    let c = cfg("llm_provider = \"claude\"\njudge_model = \"j1\"\n");
    let opts = DoctorOpts {
        cli: Some(Ok(Readiness {
            executable: "/bin/claude".to_owned(),
            version: "2".to_owned(),
            login: LoginStatus {
                authenticated: true,
                subscription: true,
                detail: String::new(),
            },
        })),
        ..DoctorOpts::default()
    };
    let text = disclose(&c, &items(&c), false, &opts).await.join("\n");
    assert!(
        text.contains("via claude CLI to its provider (remote), billing: subscription"),
        "{text}"
    );
    assert!(rig.calls().is_empty());

    let c = cfg("llm_provider = \"chatgpt\"\nllm_base_url = \"http://127.0.0.1:11434/v1\"\n");
    let text = disclose(&c, &items(&c), false, &opts).await.join("\n");
    assert!(
        text.contains("via ChatGPT sign-in to OpenAI (remote), billing: subscription"),
        "{text}"
    );
    assert!(!text.contains("127.0.0.1"), "{text}");
}

#[test]
fn pending_routes_read_configured_not_verified() {
    let c = cfg("");
    let r = Run::pending(&c);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    r.report(&mut out, &mut err);
    assert!(err.is_empty());
    assert_eq!(
        out,
        vec!["extraction + judge openai/m-a: configured, not verified (run bfm doctor --verify)"]
    );
}

struct CodexTools {
    version: &'static str,
    schema: bool,
}

impl bfm_service::llm::codex::Spawner for CodexTools {
    fn spawn<'a>(
        &'a self,
        _executable: &'a str,
        args: &'a [String],
        _input: &'a str,
        _env: &'a std::collections::BTreeMap<String, String>,
        _timeout_ms: u64,
        _signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> TransportFuture<'a, Result<bfm_service::llm::codex::SpawnResult, LlmError>> {
        Box::pin(async move {
            let done = |out: &str| bfm_service::llm::codex::SpawnResult {
                code: Some(0),
                stdout: out.to_owned(),
                stderr: String::new(),
            };
            if args.first().map(String::as_str) == Some("--version") {
                return Ok(done(self.version));
            }
            if self.schema
                && args.get(1).map(String::as_str) == Some("generate-json-schema")
                && let Some(dir) = args.last()
            {
                let _ = std::fs::write(
                    std::path::Path::new(dir).join("ClientRequest.json"),
                    "{\"dynamicTools\":true}",
                );
            }
            Ok(done(""))
        })
    }
}

async fn codex_run(spawner: CodexTools) -> Run {
    let c = cfg("llm_provider = \"codex\"\n");
    let rig = Rig::new(Ok(FACTS));
    let opts = DoctorOpts {
        spawner: Some(Arc::new(spawner)),
        ..DoctorOpts::default()
    };
    let client = rig.client();
    let deps = Deps {
        opts: &opts,
        client: &client,
        emb: None,
    };
    run(&c, items(&c), false, &deps).await
}

#[tokio::test]
async fn codex_extraction_needs_a_codex_that_accepts_tools() {
    let r = codex_run(CodexTools {
        version: "codex-cli 0.165.0\n",
        schema: true,
    })
    .await;
    match &r.res[0] {
        Outcome::Verified(d) => assert!(d.contains("accepts dynamicTools"), "{d}"),
        o => panic!("{o:?}"),
    }
    let r = codex_run(CodexTools {
        version: "codex-cli 0.200.0\n",
        schema: true,
    })
    .await;
    assert_eq!(failed(&r).0, Kind::Incompatible);
}

#[tokio::test]
async fn the_rate_sample_runs_only_after_the_routes_pass() {
    let stub = tools_ok().await;
    let c = cfg(&format!("llm_base_url = \"{}\"\n", stub.url));
    let rig = Rig::new(Ok(FACTS));
    let opts = DoctorOpts {
        rate_probe_calls: 3,
        ..DoctorOpts::default()
    };
    let client = rig.client();
    let deps = Deps {
        opts: &opts,
        client: &client,
        emb: None,
    };
    let r = run(&c, items(&c), true, &deps).await;
    assert!(!r.failed(), "{:?}", r.err);
    assert!(r.out.iter().any(|l| l.contains("3/3")), "{:?}", r.out);
    assert_eq!(rig.calls().len(), 4);
}
