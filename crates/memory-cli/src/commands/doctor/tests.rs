#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::config::{Config, parse_config};
use memory_service::doctor::{ProbeError, ProbeRequest, ProbeResponse};
use memory_service::llm::{
    CompletionResult, LlmError, Transport, TransportFuture, TransportRequest,
};

use super::*;
use crate::harness::plan::{InstallOpts, Merge, plan_for};

struct Stub {
    fail_after: Option<usize>,
    calls: std::sync::atomic::AtomicUsize,
    answer: String,
}

impl Transport for Stub {
    fn complete<'a>(
        &'a self,
        _request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let fail = self.fail_after.is_some_and(|f| n >= f);
        let answer = self.answer.clone();
        Box::pin(async move {
            if fail {
                Err(LlmError::message("429 too many requests"))
            } else {
                Ok(CompletionResult {
                    content: answer,
                    usage: None,
                })
            }
        })
    }
}

fn client(fail_after: Option<usize>) -> LlmClient {
    create_llm_client(LlmOptions {
        transport: Arc::new(Stub {
            fail_after,
            calls: std::sync::atomic::AtomicUsize::new(0),
            answer: "  ok  ".to_owned(),
        }),
        max_in_flight: 2,
        max_queue: 8,
        models: Box::new(|| ("fast-m".to_owned(), "deep-m".to_owned())),
    })
}

fn cfg(extra: &str) -> Config {
    let raw = format!(
        "data_dir = \"/tmp/nm-doctor-none\"\ntoken_store_path = \"/tmp/nm-doctor-none/t.json\"\nembedding_api_key = \"sk\"\nllm_api_key = \"k\"\nembedding_driver = \"none\"\n{extra}"
    );
    let v = memory_core::toml_json::parse(&raw).unwrap_or(JsonValue::Null);
    match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    }
}

type Answer = Arc<dyn Fn(&str) -> Result<ProbeResponse, ProbeError> + Send + Sync>;

struct Fake(Answer);

impl ProbeFetch for Fake {
    async fn fetch(
        &self,
        url: &str,
        _request: &ProbeRequest,
        _timeout: Duration,
    ) -> Result<ProbeResponse, ProbeError> {
        (self.0)(url)
    }
}

fn json(ok: bool, status: u16, body: &str) -> Result<ProbeResponse, ProbeError> {
    Ok(ProbeResponse {
        ok,
        status,
        json: Some(JsonValue::from_json_str(body).map_err(|e| e.to_string())),
    })
}

const HOME: &str = "/home/op";

fn status_for(hs: &[&str]) -> String {
    let rows: Vec<String> = hs
        .iter()
        .map(|h| {
            format!(r#"{{"harness":"{h}","installed":true,"partial":false,"servers":["memory"]}}"#)
        })
        .collect();
    format!("[{}]", rows.join(","))
}

fn list_for(hs: &[&str], events: &[&str]) -> String {
    let h: Vec<String> = hs.iter().map(|x| format!("\"{x}\"")).collect();
    let e: Vec<String> = events.iter().map(|x| format!("\"{x}\"")).collect();
    format!(
        r#"[{{"name":"memory","endpoint":"http://127.0.0.1:8788/aclp","harnesses":[{}],"events":[{}],"requests":[],"auth":{{"type":"none"}}}}]"#,
        h.join(","),
        e.join(",")
    )
}

const ALL_EVENTS: [&str; 4] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.finished",
];

fn set_aclp(deps: &mut HarnessProbe<Fake>, status: String, list: String) {
    deps.aclp_run = Box::new(move |a| {
        Ok(if a.iter().any(|x| x == "status") {
            status.clone()
        } else {
            list.clone()
        })
    });
}

const STATUS: &str = "┌  aclp\n[{\"harness\":\"claude-code\",\"installed\":true,\"partial\":false,\"servers\":[\"memory\"]},{\"harness\":\"codex\",\"installed\":false,\"partial\":false,\"servers\":[]}]\n└  Done\n";
const LIST: &str = "[{\"name\":\"memory\",\"endpoint\":\"http://127.0.0.1:8788/aclp\",\"harnesses\":[\"claude-code\"],\"events\":[\"session.started\",\"session.ended\",\"input.submitted\",\"tool.finished\"],\"requests\":[\"input.submitted\"],\"auth\":{\"type\":\"none\"}}]";

fn probe(files: BTreeMap<String, String>, answer: Answer) -> HarnessProbe<Fake> {
    HarnessProbe {
        home: HOME.to_owned(),
        env: Env::new(),
        read_text: Box::new(move |p| files.get(p).cloned()),
        executable: Box::new(|p| p == "/opt/memory/bin/memory"),
        aclp_base: Ok(vec!["aclp".to_owned()]),
        aclp_run: Box::new(|a| {
            Ok(if a.iter().any(|x| x == "status") {
                STATUS.to_owned()
            } else {
                LIST.to_owned()
            })
        }),
        fetch: Fake(answer),
        timeout_ms: 1000,
    }
}

fn install_into(files: &mut BTreeMap<String, String>, harness: &str) {
    let plan = plan_for(&InstallOpts {
        harness: harness.to_owned(),
        bin: "/opt/memory/bin/memory".to_owned(),
        url: "http://127.0.0.1:8081".to_owned(),
        namespace: "default".to_owned(),
        home: HOME.to_owned(),
        ..InstallOpts::default()
    });
    let Ok(plan) = plan else {
        panic!("plan");
    };
    for t in plan.targets {
        let body = match t.merge {
            Merge::RemoveLegacy => continue,
            _ => t.contents,
        };
        files.insert(t.path, body);
    }
}

fn installed_files() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    install_into(&mut m, "claude-code");
    m.insert(
        format!("{HOME}/.memory/harness.json"),
        r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default"}"#.to_owned(),
    );
    m
}

fn ok_answer() -> Answer {
    Arc::new(|url| {
        if url.contains("/v1/namespaces") {
            json(
                true,
                200,
                r#"{"items":["default"],"nextCursor":null,"total":1}"#,
            )
        } else {
            json(true, 200, r#"{"memories":[]}"#)
        }
    })
}

#[tokio::test]
async fn a_healthy_run_reports_provider_tiers_rate_and_harness() {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        rate_probe_calls: 3,
        ..DoctorOpts::default()
    };
    let r = run_doctor_with(&cfg(""), &client(None), None, &opts, &h).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("provider: openai-compatible at https://api.openai.com/v1"),
        "{text}"
    );
    assert!(
        text.contains("fast tier (") && text.contains("round-trip ok, ok"),
        "{text}"
    );
    assert!(text.contains("deep tier ("), "{text}");
    assert!(text.contains("sustained rate: 3/3"), "{text}");
    assert!(
        text.contains("embeddings: disabled — recall falls back to lexical search alone"),
        "{text}"
    );
    assert!(text.contains("bridge reachability: http://127.0.0.1:8081/v1/namespaces answered 200; the bridge reaches namespace default"), "{text}");
    assert!(text.contains("bridge memories: http://127.0.0.1:8081/v1/memories?namespace=default answered 200 for namespace default"), "{text}");
}

#[tokio::test]
async fn a_keyless_public_endpoint_warns() {
    let raw = "data_dir = \"/tmp/nm-doctor-none\"\ntoken_store_path = \"/tmp/nm-doctor-none/t.json\"\nembedding_api_key = \"sk\"\nembedding_driver = \"none\"\n";
    let v = memory_core::toml_json::parse(raw).unwrap_or(JsonValue::Null);
    let c = match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    };
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        rate_probe_calls: 1,
        ..DoctorOpts::default()
    };
    let r = run_doctor_with(&c, &client(None), None, &opts, &h).await;
    assert!(
        r.out
            .iter()
            .any(|l| l
                .starts_with("warning: no llm_api_key and api.openai.com is a public endpoint"))
    );
}

#[tokio::test]
async fn throttled_calls_fail_the_rate_check() {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        rate_probe_calls: 3,
        ..DoctorOpts::default()
    };
    let r = run_doctor_with(&cfg(""), &client(Some(2)), None, &opts, &h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err.contains(
            &"the provider throttled 3 of 3 calls at the projected extraction cadence".to_owned()
        ),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn a_failing_tier_is_reported_and_skips_the_rate() {
    let h = probe(installed_files(), ok_answer());
    let c = cfg("");
    let r = run_doctor_with(&c, &client(Some(0)), None, &DoctorOpts::default(), &h).await;
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err[0],
        format!("fast tier ({}): 429 too many requests", c.model_fast)
    );
    assert!(!r.out.iter().any(|l| l.starts_with("sustained rate")));
}

#[tokio::test]
async fn unrelated_native_configuration_is_not_an_installation() {
    let mut files = BTreeMap::new();
    files.insert(
        format!("{HOME}/.cursor/hooks.json"),
        r#"{"version":1,"hooks":{"sessionStart":[{"command":"other-hook"}]}}"#.to_owned(),
    );
    let result = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert_eq!(result.exit_code, 1);
    assert!(
        !result
            .out
            .iter()
            .any(|line| line.starts_with("native hooks (cursor):")),
        "{:?}",
        result.out
    );
}

#[tokio::test]
async fn native_doctor_ignores_the_ambient_namespace() {
    let mut files = BTreeMap::new();
    install_into(&mut files, "cursor");
    let answer: Answer = Arc::new(|url| {
        assert!(url.starts_with("http://127.0.0.1:8081/"), "{url}");
        if url.contains("/v1/namespaces") {
            json(
                true,
                200,
                r#"{"items":["default"],"nextCursor":null,"total":1}"#,
            )
        } else {
            assert!(url.contains("namespace=default"), "{url}");
            assert!(!url.contains("scope="), "{url}");
            json(true, 200, r#"{"memories":[]}"#)
        }
    });
    let mut deps = probe(files, answer);
    set_aclp(
        &mut deps,
        status_for(&["cursor"]),
        list_for(&["cursor"], &ALL_EVENTS),
    );
    deps.env = Env::from([(
        "MEMORY_NAMESPACE".to_owned(),
        "ambient-wrong-namespace".to_owned(),
    )]);
    let result = run_harness_doctor_with(&deps).await;
    assert_eq!(result.exit_code, 0, "{:?}", result.err);
}

#[tokio::test]
async fn a_hermes_or_openclaw_only_install_reaches_the_bridge_checks() {
    for harness in ["hermes", "openclaw"] {
        let mut files = BTreeMap::new();
        install_into(&mut files, harness);
        files.insert(
            format!("{HOME}/.memory/harness.json"),
            r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default"}"#.to_owned(),
        );
        let r = run_harness_doctor_with(&probe(files.clone(), ok_answer())).await;
        assert_eq!(r.exit_code, 0, "{harness}: {:?}", r.err);
        let text = r.out.join("\n");
        assert!(text.contains(&format!("{harness} plugin: ")), "{text}");
        assert!(text.contains("bridge reachability: "), "{text}");

        let first = files
            .keys()
            .find(|k| k.ends_with("__init__.py") || k.ends_with("index.mjs"))
            .cloned()
            .unwrap_or_default();
        files.remove(&first);
        let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
        assert_eq!(r.exit_code, 1);
        assert!(
            r.err
                .iter()
                .any(|e| e.ends_with(&format!("Run: memory install {harness}"))),
            "{:?}",
            r.err
        );
    }
}

fn add_claude_hook(m: &mut BTreeMap<String, String>, event: &str, args: serde_json::Value) {
    let p = format!("{HOME}/.claude/settings.json");
    let mut doc: serde_json::Value =
        serde_json::from_str(m.get(&p).map(String::as_str).unwrap_or("{}"))
            .unwrap_or_else(|e| panic!("{e}"));
    doc["hooks"][event] = serde_json::json!([{
        "matcher": "*",
        "hooks": [{"type": "command", "command": "node", "args": args}],
    }]);
    m.insert(p, doc.to_string());
}

type Breaker = Box<dyn Fn(&mut BTreeMap<String, String>)>;

#[tokio::test]
async fn broken_install_components_are_rejected() {
    let cases: Vec<(&str, Breaker)> = vec![(
        "earlier adapter handler",
        Box::new(|m| {
            add_claude_hook(
                m,
                "Stop",
                serde_json::json!([
                    "/home/op/.config/aclp/bin/aclp-hook.mjs",
                    "--harness",
                    "claude-code"
                ]),
            )
        }),
    )];
    for (name, break_it) in cases {
        let mut files = installed_files();
        break_it(&mut files);
        let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
        assert_eq!(r.exit_code, 1, "{name}: {:?}", r.err);
        assert!(!r.err.is_empty(), "{name}: {r:?}");
    }
}

#[tokio::test]
async fn leftover_opencode_plugins_are_flagged() {
    let mut files = installed_files();
    files.insert(
        format!("{HOME}/.config/opencode/plugins/aclp.js"),
        "// generated by memory install (0.1.0); do not edit\n".to_owned(),
    );
    let h = probe(files, ok_answer());
    let r = run_harness_doctor_with(&h).await;
    assert_eq!(r.exit_code, 1);
    let errs = r.err.join("\n");
    assert!(
        errs.contains("/home/op/.config/opencode/plugins/aclp.js still run an earlier memory integration. Run: memory install opencode"),
        "{errs}"
    );
}

#[tokio::test]
async fn the_old_stdio_registry_entry_is_flagged_and_other_servers_are_not() {
    let path = format!("{HOME}/.config/aclp/servers.json");
    let old = r#"{"version":1,"servers":[{"id":"memory","manifest":{"transport":{"type":"stdio","command":"/b/memory","args":["aclp","serve"]}}}]}"#;
    let mut files = installed_files();
    files.insert(path.clone(), old.to_owned());
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    let errs = r.err.join("\n");
    assert_eq!(r.exit_code, 1, "{errs}");
    assert!(
        errs.contains(&format!("aclp registry: {path}"))
            && errs.contains("aclp server remove memory"),
        "{errs}"
    );

    let mut files = installed_files();
    files.insert(
        path,
        r#"{"version":1,"servers":[{"id":"endurance","endpoint":"https://e.example/aclp"}]}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert!(
        !r.err.iter().any(|e| e.contains("aclp registry")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn an_unreachable_namespace_is_a_failure() {
    let answer: Answer = Arc::new(|_| {
        json(
            true,
            200,
            r#"{"items":["other"],"nextCursor":null,"total":1}"#,
        )
    });
    let r = run_harness_doctor_with(&probe(installed_files(), answer)).await;
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].contains("does not reach namespace default - it reaches other, so every observation it posts is refused"), "{:?}", r.err);
}

#[tokio::test]
async fn a_socket_failure_names_the_reason() {
    let answer: Answer =
        Arc::new(|_| Err(ProbeError::new(Some("ECONNREFUSED"), "connection refused")));
    let r = run_harness_doctor_with(&probe(installed_files(), answer)).await;
    assert!(r.err[0].starts_with("bridge reachability: http://127.0.0.1:8081/v1/namespaces is unreachable - the server answered but the memory service is not running"), "{:?}", r.err);
}

struct FakeDecider(Result<&'static str, memory_service::decide::DecideError>);

impl DecisionModel for FakeDecider {
    fn caps(&self) -> memory_service::decide::DecisionCaps {
        memory_service::decide::jev::CAPS
    }

    fn decide<'a>(&'a self, req: &'a DecisionRequest) -> memory_service::decide::DecideFuture<'a> {
        let r = self
            .0
            .clone()
            .map(|label| memory_service::decide::Decision {
                model: "fake-1".to_owned(),
                answers: vec![memory_service::decide::Answer::Choice {
                    label: label.to_owned(),
                    confidence: Some(0.9),
                    probs: None,
                }],
                usage: None,
            });
        let n = req.questions.len();
        Box::pin(async move {
            assert_eq!(n, 1);
            r
        })
    }
}

fn with_decider(r: Result<DecisionCheck, String>) -> DoctorOpts {
    let ticks = std::sync::atomic::AtomicUsize::new(0);
    DoctorOpts {
        rate_probe_calls: 1,
        now: Box::new(move || {
            40.0 * ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as f64
        }),
        decision: Some(r),
        ..DoctorOpts::default()
    }
}

#[tokio::test]
async fn a_configured_decision_model_reports_its_latency() {
    let h = probe(installed_files(), ok_answer());
    let opts = with_decider(Ok(DecisionCheck {
        label: "jev at https://api.typesafe.ai (jev-latest)".to_owned(),
        model: Arc::new(FakeDecider(Ok("blue"))),
    }));
    let r = run_doctor_with(&cfg(""), &client(None), None, &opts, &h).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.iter().any(|l| l.starts_with("decision model: jev at https://api.typesafe.ai (jev-latest) answered a two-option choice in ") && l.ends_with(" ms (model fake-1)")),
        "{:?}",
        r.out
    );
}

#[tokio::test]
async fn a_failing_decision_model_is_classified_and_fails() {
    let h = probe(installed_files(), ok_answer());
    let opts = with_decider(Ok(DecisionCheck {
        label: "openai at https://api.openai.com (gpt-6-luna)".to_owned(),
        model: Arc::new(FakeDecider(Err(memory_service::decide::DecideError::Auth(
            "HTTP 401: bad key".to_owned(),
        )))),
    }));
    let r = run_doctor_with(&cfg(""), &client(None), None, &opts, &h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err.contains(
            &"decision model (openai at https://api.openai.com (gpt-6-luna)): auth: HTTP 401: bad key"
                .to_owned()
        ),
        "{:?}",
        r.err
    );
    let bad = with_decider(Err(
        "decision_api_key (or MEMORY_DECISION_API_KEY) is required for decision provider jev"
            .to_owned(),
    ));
    let r = run_doctor_with(&cfg(""), &client(None), None, &bad, &h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.starts_with("decision model: decision_api_key")),
        "{:?}",
        r.err
    );
}

fn with_tools(url: &str) -> DoctorOpts {
    memory_service::tls::install_crypto_provider();
    let transport = OpenAiTransport::connect(url, None).expect("connect");
    DoctorOpts {
        rate_probe_calls: 1,
        tools: Some(Ok(ToolsCheck {
            label: "openai at the stub (m1)".to_owned(),
            transport: Arc::new(transport),
            model: "m1".to_owned(),
            timeout_ms: 5000,
        })),
        ..DoctorOpts::default()
    }
}

#[tokio::test]
async fn an_endpoint_that_accepts_tools_passes_the_tool_calling_check() {
    let stub = super::super::test_http::serve(|_| {
        (
            200,
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"a","function":{"name":"ping","arguments":"{}"}}]}}]}"#
                .to_owned(),
        )
    })
    .await;
    let h = probe(installed_files(), ok_answer());
    let r = run_doctor_with(&cfg(""), &client(None), None, &with_tools(&stub.url), &h).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.iter().any(|l| l
            .starts_with("tool calling: openai at the stub (m1) accepted a tools request in ")
            && l.ends_with("(model m1, the model called the probe tool)")),
        "{:?}",
        r.out
    );
    let sent = stub.requests().join("\n");
    assert!(sent.contains("\"tool_choice\":\"auto\""), "{sent}");
    assert!(sent.contains("\"name\":\"ping\""), "{sent}");
}

#[tokio::test]
async fn an_endpoint_that_rejects_tools_fails_the_tool_calling_check() {
    let stub = super::super::test_http::serve(|_| {
        (
            400,
            r#"{"error":{"message":"tools are not supported"}}"#.to_owned(),
        )
    })
    .await;
    let h = probe(installed_files(), ok_answer());
    let r = run_doctor_with(&cfg(""), &client(None), None, &with_tools(&stub.url), &h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err.iter().any(
            |l| l.starts_with("tool calling (openai at the stub (m1)): ")
                && l.contains("HTTP 400: tools are not supported")
        ),
        "{:?}",
        r.err
    );
}

#[test]
fn the_tool_calling_check_applies_only_to_openai_compatible_providers() {
    assert!(tools_check(&cfg("llm_provider = \"claude\"\n")).is_none());
    assert!(tools_check(&cfg("llm_provider = \"codex\"\n")).is_none());
    assert!(matches!(tools_check(&cfg("")), Some(Ok(_))));
}

#[test]
fn the_decision_check_follows_the_config() {
    assert!(decision_check(&cfg("")).is_none());
    let chat = decision_check(&cfg("decision_provider = \"chat\"\n"));
    match chat {
        Some(Ok(d)) => assert_eq!(d.label, "chat model (fast tier)"),
        _ => panic!("chat was not selected"),
    }
    let keyless = decision_check(&cfg("decision_provider = \"jev\"\n"));
    assert!(
        matches!(&keyless, Some(Err(e)) if e.contains("decision_api_key (or MEMORY_DECISION_API_KEY) is required")),
        "{:?}",
        keyless.map(|r| r.map(|d| d.label))
    );
    let keyed = decision_check(&cfg(
        "decision_provider = \"openai\"\ndecision_api_key = \"k\"\ndecision_model = \"m-1\"\n",
    ));
    match keyed {
        Some(Ok(d)) => assert_eq!(d.label, "openai at https://api.openai.com (m-1)"),
        _ => panic!("openai was not selected"),
    }
}

fn ready(authenticated: bool, subscription: bool) -> Readiness {
    Readiness {
        executable: "/usr/local/bin/claude".to_owned(),
        version: "2.1.306 (Claude Code)".to_owned(),
        login: LoginStatus {
            authenticated,
            subscription,
            detail: if authenticated {
                "authenticated with a Claude max subscription".to_owned()
            } else {
                "not logged in - run `claude auth login`".to_owned()
            },
        },
    }
}

async fn doctor_cli(provider: &str, cli: Result<Readiness, String>) -> CommandResult {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        rate_probe_calls: 1,
        cli: Some(cli),
        ..DoctorOpts::default()
    };
    let c = cfg(&format!("llm_provider = \"{provider}\"\n"));
    run_doctor_with(&c, &client(None), None, &opts, &h).await
}

#[tokio::test]
async fn a_ready_claude_backend_reports_its_binary_and_login() {
    let r = doctor_cli("claude", Ok(ready(true, true))).await;
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err,
        ["provider claude cannot serve extraction tools - use openai or codex"]
    );
    let text = r.out.join("\n");
    assert!(text.contains("provider: claude CLI (claude)"), "{text}");
    assert!(
        text.contains("claude CLI: /usr/local/bin/claude (2.1.306 (Claude Code))"),
        "{text}"
    );
    assert!(
        text.contains("claude auth: authenticated with a Claude max subscription"),
        "{text}"
    );
    assert!(
        !text.contains("warning: authenticated by API key"),
        "{text}"
    );
}

#[tokio::test]
async fn a_signed_out_or_missing_cli_fails_the_check() {
    let r = doctor_cli("claude", Ok(ready(false, false))).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .contains(&"claude is not authenticated - extraction cannot run".to_owned())
    );
    let r = doctor_cli(
        "opencode",
        Err("opencode was not found on PATH; set opencode_executable to its full path".to_owned()),
    )
    .await;
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err.first().map(String::as_str),
        Some(
            "opencode CLI: opencode was not found on PATH; set opencode_executable to its full path"
        )
    );
    let r = doctor_cli("claude", Ok(ready(true, false))).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.out
            .join("\n")
            .contains("warning: authenticated by API key")
    );
}

struct CodexTools {
    version: &'static str,
    schema: bool,
}

impl Spawner for CodexTools {
    fn spawn<'a>(
        &'a self,
        _executable: &'a str,
        args: &'a [String],
        _input: &'a str,
        _env: &'a BTreeMap<String, String>,
        _timeout_ms: u64,
        _signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> TransportFuture<'a, Result<memory_service::llm::codex::SpawnResult, LlmError>> {
        Box::pin(async move {
            let done = |out: &str| memory_service::llm::codex::SpawnResult {
                code: Some(0),
                stdout: out.to_owned(),
                stderr: String::new(),
            };

            if args.first().map(String::as_str) == Some("--version") {
                return Ok(done(self.version));
            }

            if args.get(1).map(String::as_str) == Some("generate-json-schema") {
                if self.schema
                    && let Some(dir) = args.last()
                {
                    let _ = std::fs::write(
                        std::path::Path::new(dir).join("ClientRequest.json"),
                        "{\"dynamicTools\":true}",
                    );
                }

                return Ok(done(""));
            }

            Ok(done(""))
        })
    }
}

async fn doctor_codex(login: LoginStatus, spawner: CodexTools) -> CommandResult {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        rate_probe_calls: 1,
        login: Some(login),
        spawner: Some(Arc::new(spawner)),
        ..DoctorOpts::default()
    };
    let c = cfg("llm_provider = \"codex\"\n");
    run_doctor_with(&c, &client(None), None, &opts, &h).await
}

fn codex_login(authenticated: bool) -> LoginStatus {
    LoginStatus {
        authenticated,
        subscription: true,
        detail: if authenticated {
            "Logged in using ChatGPT".to_owned()
        } else {
            "Not logged in".to_owned()
        },
    }
}

#[tokio::test]
async fn a_supported_codex_reports_that_tool_extraction_can_run() {
    let r = doctor_codex(
        codex_login(true),
        CodexTools {
            version: "codex-cli 0.165.0\n",
            schema: true,
        },
    )
    .await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.contains(
            &"codex tools: codex 0.165.0 app-server accepts dynamicTools and the containment flags"
                .to_owned()
        ),
        "{:?}",
        r.out
    );
}

#[tokio::test]
async fn an_unsupported_or_incapable_codex_warns_without_failing_doctor() {
    let r = doctor_codex(
        codex_login(true),
        CodexTools {
            version: "codex-cli 0.200.0\n",
            schema: true,
        },
    )
    .await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.iter().any(
            |l| l.starts_with("warning: codex tools: codex 0.200.0 is not a supported version")
        ),
        "{:?}",
        r.out
    );

    let r = doctor_codex(
        codex_login(true),
        CodexTools {
            version: "codex-cli 0.165.0\n",
            schema: false,
        },
    )
    .await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.contains(
            &"warning: codex tools: codex 0.165.0 app-server does not accept dynamicTools"
                .to_owned()
        ),
        "{:?}",
        r.out
    );
}

#[tokio::test]
async fn a_signed_out_codex_is_not_probed_for_tools() {
    let r = doctor_codex(
        codex_login(false),
        CodexTools {
            version: "codex-cli 0.165.0\n",
            schema: true,
        },
    )
    .await;
    assert_eq!(r.exit_code, 1);
    assert!(
        !r.out.iter().any(|l| l.contains("codex tools")),
        "{:?}",
        r.out
    );
}

#[tokio::test]
async fn the_cli_check_only_runs_for_the_cli_backends() {
    assert!(cli_check(&cfg("")).await.is_none());
    assert!(
        cli_check(&cfg("llm_provider = \"codex\"\n"))
            .await
            .is_none()
    );
    let c = cfg("llm_provider = \"claude\"\nclaude_executable = \"/nonexistent/claude\"\n");
    let r = cli_check(&c).await.unwrap_or_else(|| panic!("skipped"));
    assert!(
        r.err()
            .is_some_and(|e| e.ends_with("set claude_executable to its full path")),
    );
}

#[tokio::test]
async fn a_configured_aclp_endpoint_must_admit_a_notification() {
    let mut files = installed_files();
    files.insert(
        format!("{HOME}/.memory/harness.json"),
        r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default","aclpUrl":"http://127.0.0.1:8082/aclp"}"#.to_owned(),
    );
    let answer = |aclp: u16| -> Answer {
        Arc::new(move |url| {
            if url.ends_with("/aclp") {
                Ok(ProbeResponse {
                    ok: aclp < 300,
                    status: aclp,
                    json: None,
                })
            } else if url.contains("/v1/namespaces") {
                json(
                    true,
                    200,
                    r#"{"items":["default"],"nextCursor":null,"total":1}"#,
                )
            } else {
                json(true, 200, r#"{"memories":[]}"#)
            }
        })
    };
    let admitted = run_harness_doctor_with(&probe(files.clone(), answer(202))).await;
    assert!(
        admitted
            .out
            .iter()
            .any(|l| l.contains("aclp endpoint: http://127.0.0.1:8082/aclp admitted")),
        "{:?}",
        admitted
    );
    let refused = run_harness_doctor_with(&probe(files, answer(400))).await;
    assert_ne!(refused.exit_code, 0);
    assert!(
        refused
            .err
            .iter()
            .any(|l| l.contains("answered 400 instead of 202")),
        "{:?}",
        refused.err
    );
}

#[tokio::test]
async fn a_fresh_install_reports_its_aclp_hook_and_server() {
    let r = run_harness_doctor_with(&probe(installed_files(), ok_answer())).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("aclp hook (claude-code): installed"),
        "{text}"
    );
    assert!(
        text.contains("aclp server (claude-code): memory at http://127.0.0.1:8788/aclp"),
        "{text}"
    );
}

#[tokio::test]
async fn no_aclp_hook_anywhere_names_the_fix() {
    let mut deps = probe(BTreeMap::new(), ok_answer());
    set_aclp(&mut deps, "[]".to_owned(), "[]".to_owned());
    let r = run_harness_doctor_with(&deps).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err[0].starts_with("harness hooks: no ACLP hook is installed for any harness")
            && r.err[0].ends_with("Run: memory install claude-code"),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn every_aclp_harness_is_checked_with_its_own_environment_path() {
    for harness in crate::harness::native::IDS {
        let mut deps = probe(installed_files(), ok_answer());
        deps.env = Env::from([("XDG_CONFIG_HOME".to_owned(), "/custom/config".to_owned())]);
        set_aclp(
            &mut deps,
            status_for(&[harness]),
            list_for(&[harness], &ALL_EVENTS),
        );
        let r = run_harness_doctor_with(&deps).await;
        assert_eq!(r.exit_code, 0, "{harness}: {:?}", r.err);
        assert!(
            r.out
                .iter()
                .any(|l| l == &format!("aclp hook ({harness}): installed")),
            "{harness}: {:?}",
            r.out
        );
    }
}

#[tokio::test]
async fn a_missing_memory_registration_is_a_failure() {
    let mut deps = probe(installed_files(), ok_answer());
    set_aclp(&mut deps, status_for(&["claude-code"]), "[]".to_owned());
    let r = run_harness_doctor_with(&deps).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.contains("aclp server: memory is not registered")
                && l.contains("Run: memory install claude-code")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn a_registration_for_other_harnesses_does_not_cover_this_one() {
    let mut deps = probe(installed_files(), ok_answer());
    set_aclp(
        &mut deps,
        status_for(&["claude-code"]),
        list_for(&["codex"], &ALL_EVENTS),
    );
    let r = run_harness_doctor_with(&deps).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.contains("memory is not registered for claude-code")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn events_the_user_turned_off_are_a_warning_not_a_failure() {
    let mut deps = probe(installed_files(), ok_answer());
    set_aclp(
        &mut deps,
        status_for(&["claude-code"]),
        list_for(&["claude-code"], &["session.started"]),
    );
    let r = run_harness_doctor_with(&deps).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out.iter().any(|l| l.starts_with("warning: aclp server: memory is not shared session.ended, input.submitted, tool.finished")),
        "{:?}",
        r.out
    );
}

#[tokio::test]
async fn a_hook_missing_from_aclp_status_is_a_failure() {
    let mut files = installed_files();
    add_native_hook(&mut files);
    let mut deps = probe(files, ok_answer());
    set_aclp(
        &mut deps,
        "[{\"harness\":\"claude-code\",\"installed\":false,\"partial\":false,\"servers\":[]}]"
            .to_owned(),
        list_for(&["claude-code"], &ALL_EVENTS),
    );
    let r = run_harness_doctor_with(&deps).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.contains("aclp hook (claude-code): not installed")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn missing_aclp_tooling_is_a_warning_when_a_native_leftover_exists() {
    let mut files = installed_files();
    add_native_hook(&mut files);
    let mut deps = probe(files, ok_answer());
    deps.aclp_base = Err("ACLP hooks need Node.js 22+".to_owned());
    let r = run_harness_doctor_with(&deps).await;
    assert!(
        r.out
            .iter()
            .any(|l| l.starts_with("warning: aclp: ACLP hooks need Node.js 22+")),
        "{:?}",
        r.out
    );
}

fn add_native_hook(m: &mut BTreeMap<String, String>) {
    let p = format!("{HOME}/.claude/settings.json");
    let doc = serde_json::json!({"hooks": {"UserPromptSubmit": [{"matcher": "*", "hooks": [{"type": "command", "command": "'/opt/memory/bin/memory' hook claude-code UserPromptSubmit --timeout-ms 9850 --settings-file '/home/op/.memory/harness.json' # memory-native:claude-code"}]}]}});
    m.insert(p, doc.to_string());
}

#[tokio::test]
async fn memorys_own_native_hooks_are_flagged_as_superseded() {
    let mut files = installed_files();
    add_native_hook(&mut files);
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    let errs = r.err.join("\n");
    assert_eq!(r.exit_code, 1, "{errs}");
    assert!(
        errs.contains("/home/op/.claude/settings.json still holds memory's native hooks, which the ACLP hook supersedes. Run: memory install claude-code"),
        "{errs}"
    );
}

#[tokio::test]
async fn the_old_adapter_runtime_dir_is_flagged_but_the_aclp_ts_runtime_is_not() {
    let mut files = installed_files();
    add_claude_hook(
        &mut files,
        "Stop",
        serde_json::json!(["/home/op/.config/aclp/runtime/aclp-hook.js", "claude-code"]),
    );
    let r = run_harness_doctor_with(&probe(files.clone(), ok_answer())).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    add_claude_hook(
        &mut files,
        "Stop",
        serde_json::json!(["/home/op/.config/aclp/bin/aclp-hook.mjs", "claude-code"]),
    );
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err.join("\n").contains("harness hooks (claude-code)"),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn an_aclp_managed_opencode_plugin_is_not_flagged() {
    let mut files = BTreeMap::new();
    files.insert(
        format!("{HOME}/.config/opencode/plugins/aclp.js"),
        "// Managed by aclp; reinstall with `npx aclp install opencode`.\n".to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert!(
        !r.out.join("\n").contains("was not written by memory"),
        "{:?}",
        r.out
    );
}
