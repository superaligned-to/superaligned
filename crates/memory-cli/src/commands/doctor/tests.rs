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
use crate::harness::install::{filter_hooks, merge_registry};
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
        r#"{{"dataDir":"/tmp/nm-doctor-none","tokenStorePath":"/tmp/nm-doctor-none/t.json","embeddingApiKey":"sk","llmApiKey":"k","embeddingDriver":"none"{extra}}}"#
    );
    let v = JsonValue::from_json_str(&raw).unwrap_or(JsonValue::Null);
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

fn probe(files: BTreeMap<String, String>, answer: Answer) -> HarnessProbe<Fake> {
    HarnessProbe {
        home: HOME.to_owned(),
        env: Env::new(),
        read_text: Box::new(move |p| files.get(p).cloned()),
        executable: Box::new(|p| p == "/opt/memory/bin/memory"),
        handshake: Box::new(|_| Ok(12)),
        fetch: Fake(answer),
        timeout_ms: 1000,
        resolve: Some(AccessResolution::Token("stub-access".to_owned())),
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
        let cur = files
            .get(&t.path)
            .and_then(|r| match JsonValue::from_json_str(r) {
                Ok(JsonValue::Object(o)) => Some(o),
                _ => None,
            });
        let inc = match JsonValue::from_json_str(&t.contents) {
            Ok(JsonValue::Object(o)) => o,
            _ => Vec::new(),
        };
        let body = match t.merge {
            Merge::Remove | Merge::RemoveLegacy => continue,
            Merge::JsonFilterHooks => {
                JsonValue::Object(filter_hooks(cur.as_deref(), &inc)).to_json_string()
            }
            Merge::JsonMergeAclpRegistry => JsonValue::Object(
                merge_registry(cur.as_deref(), &inc, &|| "i-1".to_owned()).unwrap_or_default(),
            )
            .to_json_string(),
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
        r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default","clientId":"memory-cli"}"#.to_owned(),
    );
    m
}

fn ok_answer() -> Answer {
    Arc::new(|url| {
        if url.contains("/v1/namespaces") {
            json(true, 200, r#"["default"]"#)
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
    assert!(text.contains("bridge reachability: http://127.0.0.1:8081/v1/namespaces answered 200; the bridge's credential reaches namespace default"), "{text}");
    assert!(text.contains("bridge memories: http://127.0.0.1:8081/v1/memories?namespace=default answered 200 for namespace default"), "{text}");
}

#[tokio::test]
async fn a_keyless_public_endpoint_warns() {
    let raw = r#"{"dataDir":"/tmp/nm-doctor-none","tokenStorePath":"/tmp/nm-doctor-none/t.json","embeddingApiKey":"sk","embeddingDriver":"none"}"#;
    let v = JsonValue::from_json_str(raw).unwrap_or(JsonValue::Null);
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
    assert!(r.out.iter().any(|l| l.starts_with("warning: no llmApiKey and api.openai.com is a public endpoint")));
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
async fn harness_not_installed_names_every_config_path() {
    let h = probe(BTreeMap::new(), ok_answer());
    let r = run_harness_doctor_with(&h).await;
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].starts_with("harness hooks: not installed - no harness config at /home/op/.claude/settings.json or /home/op/.codex/hooks.json or "));
    assert!(r.err[0].ends_with(". Run: memory install claude-code"));
}

#[tokio::test]
async fn native_installs_report_their_environment_selected_registration() {
    for harness in crate::harness::native::IDS {
        let env = Env::from([
            ("OMP_PROFILE".to_owned(), "work".to_owned()),
            ("XDG_CONFIG_HOME".to_owned(), "/custom/config".to_owned()),
            ("COPILOT_HOME".to_owned(), "/custom/copilot".to_owned()),
        ]);
        let plan = crate::harness::plan::plan_for_env(
            &InstallOpts {
                harness: harness.to_owned(),
                home: HOME.to_owned(),
                bin: "/opt/memory/bin/memory".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                namespace: "default".to_owned(),
                ..InstallOpts::default()
            },
            &env,
        )
        .expect("native harness install plan should be valid");
        let path = crate::harness::native::config_path(harness, HOME, &env)
            .expect("native harness should have an environment-selected configuration path");
        let mut files = BTreeMap::new();
        for target in plan.targets {
            if !matches!(target.merge, Merge::Remove | Merge::RemoveLegacy) {
                files.insert(target.path, target.contents);
            }
        }
        files.insert(
            format!("{HOME}/.memory/harness.json"),
            r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default"}"#.to_owned(),
        );
        let mut deps = probe(files, ok_answer());
        deps.env = env;
        let result = run_harness_doctor_with(&deps).await;
        assert_eq!(result.exit_code, 0, "{harness}: {:?}", result.err);
        assert!(
            result
                .out
                .iter()
                .any(|line| line.contains(harness) && line.contains(&path)),
            "{harness}: {:?}",
            result.out
        );
        assert!(
            !result
                .out
                .iter()
                .any(|line| line.starts_with("aclp handshake"))
        );
    }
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
async fn native_doctor_probes_selected_settings_not_the_default_account() {
    let selected = "/accounts/work.json";
    let plan = crate::harness::plan::plan_for_env(
        &InstallOpts {
            harness: "cursor".to_owned(),
            home: HOME.to_owned(),
            bin: "/opt/memory/bin/memory".to_owned(),
            url: "http://127.0.0.1:8787".to_owned(),
            namespace: "default".to_owned(),
            settings_file: Some(selected.to_owned()),
            ..InstallOpts::default()
        },
        &Env::new(),
    )
    .expect("Cursor install plan with selected settings should be valid");
    let mut files = BTreeMap::new();
    for target in plan.targets {
        if !matches!(target.merge, Merge::Remove | Merge::RemoveLegacy) {
            files.insert(target.path, target.contents);
        }
    }
    files.insert(
        selected.to_owned(),
        r#"{"version":2,"url":"http://selected:8081","namespace":"default"}"#.to_owned(),
    );
    files.insert(
        format!("{HOME}/.memory/harness.json"),
        r#"{"version":2,"url":"http://wrong-account:8081","namespace":"default"}"#.to_owned(),
    );
    let answer: Answer = Arc::new(|url| {
        assert!(url.starts_with("http://selected:8081/"), "{url}");
        assert!(!url.contains("wrong-account"), "{url}");
        if url.ends_with("/auth/status") {
            json(
                true,
                200,
                r#"{"mode":"oauth","exposed":false,"publicUrl":null}"#,
            )
        } else if url.contains("/v1/namespaces") {
            json(true, 200, r#"["default"]"#)
        } else {
            json(true, 200, r#"{"memories":[]}"#)
        }
    });
    let mut deps = probe(files, answer);
    deps.env = Env::from([
        (
            "MEMORY_URL".to_owned(),
            "http://ambient-wrong:8081".to_owned(),
        ),
        ("MEMORY_TOKEN".to_owned(), "wrong-account-token".to_owned()),
        (
            "MEMORY_CLIENT_ID".to_owned(),
            "wrong-account-client".to_owned(),
        ),
        (
            "MEMORY_NAMESPACE".to_owned(),
            "wrong-account-namespace".to_owned(),
        ),
    ]);
    let result = run_harness_doctor_with(&deps).await;
    assert_eq!(result.exit_code, 0, "{:?}", result.err);
}

#[tokio::test]
async fn native_local_no_login_does_not_require_cached_credentials() {
    let mut files = BTreeMap::new();
    install_into(&mut files, "cursor");
    let answer: Answer = Arc::new(|url| {
        assert!(url.starts_with("http://127.0.0.1:8081/"), "{url}");
        if url.ends_with("/auth/status") {
            json(
                true,
                200,
                r#"{"mode":"none","exposed":false,"publicUrl":null}"#,
            )
        } else if url.contains("/v1/namespaces") {
            json(true, 200, r#"["default"]"#)
        } else {
            assert!(url.contains("namespace=default"), "{url}");
            assert!(!url.contains("scope="), "{url}");
            json(true, 200, r#"{"memories":[]}"#)
        }
    });
    let mut deps = probe(files, answer);
    deps.env = Env::from([
        ("MEMORY_TOKEN".to_owned(), "ambient-wrong-token".to_owned()),
        (
            "MEMORY_CLIENT_ID".to_owned(),
            "ambient-wrong-client".to_owned(),
        ),
        (
            "MEMORY_NAMESPACE".to_owned(),
            "ambient-wrong-namespace".to_owned(),
        ),
    ]);
    // The server confirms local no-auth before credential resolution; no cached
    // credential is required for this probe.
    let result = run_harness_doctor_with(&deps).await;
    assert_eq!(result.exit_code, 0, "{:?}", result.err);
}

#[tokio::test]
async fn native_plugin_modules_must_exist_and_match_the_shipped_assets() {
    for harness in ["omp", "amp", "cline-cli"] {
        for module in [format!("{harness}.mjs"), "process.mjs".to_owned()] {
            for corrupt in [false, true] {
                let mut files = BTreeMap::new();
                install_into(&mut files, harness);
                let path = format!("{HOME}/.memory/agents/native/{module}");
                if corrupt {
                    files.insert(path.clone(), "export default {};".to_owned());
                } else {
                    files.remove(&path);
                }
                let result = run_harness_doctor_with(&probe(files, ok_answer())).await;
                assert_eq!(result.exit_code, 1, "{harness}: {path}: {:?}", result.out);
                assert!(
                    result.err.iter().any(|line| line.contains(&path)),
                    "{:?}",
                    result.err
                );
            }
        }
    }
}

#[tokio::test]
async fn native_plugin_loader_must_import_the_managed_factory() {
    let mut files = BTreeMap::new();
    install_into(&mut files, "omp");
    let path = crate::harness::native::config_path("omp", HOME, &Env::new())
        .expect("OMP should have a configuration path");
    let loader = files
        .get_mut(&path)
        .expect("installed OMP files should contain the plugin loader");
    *loader = loader.replace("/native/omp.mjs", "/native/unmanaged.mjs");
    let result = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert_eq!(result.exit_code, 1, "{:?}", result.out);
}

#[tokio::test]
async fn a_fresh_install_reports_the_adapter_hooks_registry_and_handshake() {
    let r = run_harness_doctor_with(&probe(installed_files(), ok_answer())).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(text.contains("aclp adapter: /home/op/.config/aclp/bin/aclp-hook.mjs (@superaligned/aclp-harness 0.1.0"), "{text}");
    assert!(text.contains("aclp handshake (memory): /opt/memory/bin/memory aclp serve initialized, resolved and exited in 12 ms"), "{text}");
}

#[tokio::test]
async fn a_hermes_or_openclaw_only_install_reaches_the_bridge_checks() {
    for harness in ["hermes", "openclaw"] {
        let mut files = BTreeMap::new();
        install_into(&mut files, harness);
        files.insert(
            format!("{HOME}/.memory/harness.json"),
            r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default","clientId":"memory-cli"}"#.to_owned(),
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

#[tokio::test]
async fn only_a_token_in_a_memory_registry_entry_is_a_leak() {
    let reg = format!("{HOME}/.config/aclp/servers.json");
    let run = |edit: &dyn Fn(&str) -> String| {
        let mut files = installed_files();
        let raw = files.get(&reg).cloned().unwrap_or_default();
        files.insert(reg.clone(), edit(&raw));
        probe(files, ok_answer())
    };
    let foreign =
        r#"{"id":"other","manifest":{"server":{"id":"other"}},"env":{"token":"x"},"harnesses":[]}"#;
    let h = run(&|raw: &str| {
        raw.replacen("\"servers\":[", &format!("\"servers\":[{foreign},"), 1)
            .replacen("\"id\":\"memory\"", "\"id\":\"column_store\"", 1)
    });
    let r = run_harness_doctor_with(&h).await;
    assert!(
        !r.err.iter().any(|e| e.contains("carries a credential")),
        "{:?}",
        r.err
    );
    let token = format!("mn_{}", "0a".repeat(20));
    let h = run(&|raw: &str| raw.replacen("\"id\":\"memory\"", &format!("\"id\":\"{token}\""), 1));
    let r = run_harness_doctor_with(&h).await;
    assert!(
        r.err
            .iter()
            .any(|e| e.starts_with("aclp registry: ") && e.contains("carries a credential")),
        "{:?}",
        r.err
    );
}

type Breaker = Box<dyn Fn(&mut BTreeMap<String, String>)>;

#[tokio::test]
async fn broken_install_components_are_rejected() {
    let reg = format!("{HOME}/.config/aclp/servers.json");
    let settings = format!("{HOME}/.claude/settings.json");
    let adapter = format!("{HOME}/.config/aclp/bin/aclp-hook.mjs");
    let cases: Vec<(&str, Breaker)> = vec![
        (
            "registry command",
            Box::new(move |m| {
                let raw = m.get(&reg).cloned().unwrap_or_default();
                m.insert(
                    reg.clone(),
                    raw.replace("/opt/memory/bin/memory", "/gone/memory"),
                );
            }),
        ),
        (
            "legacy handler",
            Box::new(move |m| {
                let raw = m.get(&settings).cloned().unwrap_or_default();
                m.insert(
                    settings.clone(),
                    raw.replacen(
                        "\"hooks\":{",
                        "\"hooks\":{\"SessionEnd\":[{\"matcher\":\"*\",\"hooks\":[{\"type\":\"command\",\"command\":\"node\",\"args\":[\"/opt/hooks/nevermem-hook.mjs\",\"session-end\"]}]}],",
                        1,
                    ),
                );
            }),
        ),
        (
            "adapter",
            Box::new(move |m| {
                m.remove(&adapter);
            }),
        ),
    ];
    for (name, break_it) in cases {
        let mut files = installed_files();
        break_it(&mut files);
        let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
        assert_eq!(r.exit_code, 1, "{name}: {:?}", r.err);
        assert!(!r.err.is_empty(), "{name}: {r:?}");
    }
}

#[tokio::test]
async fn a_failed_handshake_shows_the_bridge_stderr() {
    let mut h = probe(installed_files(), ok_answer());
    h.handshake = Box::new(|_| Err("exited with 1; stderr: boom".to_owned()));
    let r = run_harness_doctor_with(&h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.contains("aclp handshake (memory)") && l.contains("stderr: boom")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn leftover_opencode_plugins_are_flagged() {
    let mut files = installed_files();
    files.insert(
        format!("{HOME}/.config/opencode/plugins/nevermem.ts"),
        "const HOOK_MODULE = \"/opt/hooks/nevermem-hook.mjs\";".to_owned(),
    );
    let h = probe(files, ok_answer());
    let r = run_harness_doctor_with(&h).await;
    assert_eq!(r.exit_code, 1);
    let errs = r.err.join("\n");
    assert!(
        errs.contains("legacy plugin: /home/op/.config/opencode/plugins/nevermem.ts"),
        "{errs}"
    );
}

#[test]
fn the_live_handshake_talks_to_a_real_process() {
    let env = vec![("PATH".to_owned(), "/bin:/usr/bin".to_owned())];
    let ok = harness::Spawn {
        argv: vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            r#"while read l; do case "$l" in *initialize*) echo '{"jsonrpc":"2.0","id":"init","result":{}}';; *resolve*) echo '{"jsonrpc":"2.0","id":"probe","result":{"items":[]}}';; esac; done"#.to_owned(),
        ],
        env: env.clone(),
        init: JsonValue::from_json_str(r#"{"method":"initialize"}"#).unwrap_or(JsonValue::Null),
        resolve: JsonValue::from_json_str(r#"{"method":"context/resolve"}"#).unwrap_or(JsonValue::Null),
    };
    assert!(harness::live_handshake(&ok).is_ok());
    let bad = harness::Spawn {
        argv: vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "echo boom >&2; exit 1".to_owned(),
        ],
        env,
        init: ok.init.clone(),
        resolve: ok.resolve.clone(),
    };
    let e = harness::live_handshake(&bad).err().unwrap_or_default();
    assert!(e.contains("stderr: boom"), "{e}");
}

#[tokio::test]
async fn an_unreachable_namespace_is_a_failure() {
    let answer: Answer = Arc::new(|_| json(true, 200, r#"["other"]"#));
    let r = run_harness_doctor_with(&probe(installed_files(), answer)).await;
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].contains("does not reach namespace default - it reaches other, so every observation it posts is refused"), "{:?}", r.err);
}

#[tokio::test]
async fn a_refused_credential_stops_before_the_probe() {
    let mut h = probe(installed_files(), ok_answer());
    h.resolve = Some(AccessResolution::Refused {
        code: "x".to_owned(),
        message: "gone".to_owned(),
        first_time: true,
    });
    let r = run_harness_doctor_with(&h).await;
    assert_eq!(r.err, vec!["bridge credential: gone".to_owned()]);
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
        "decisionApiKey (or MEMORY_DECISION_API_KEY) is required for decision provider jev"
            .to_owned(),
    ));
    let r = run_doctor_with(&cfg(""), &client(None), None, &bad, &h).await;
    assert_eq!(r.exit_code, 1);
    assert!(
        r.err
            .iter()
            .any(|l| l.starts_with("decision model: decisionApiKey")),
        "{:?}",
        r.err
    );
}

#[test]
fn the_decision_check_follows_the_config() {
    assert!(decision_check(&cfg("")).is_none());
    let chat = decision_check(&cfg(r#","decisionProvider":"chat""#));
    match chat {
        Some(Ok(d)) => assert_eq!(d.label, "chat model (fast tier)"),
        _ => panic!("chat was not selected"),
    }
    let keyless = decision_check(&cfg(r#","decisionProvider":"jev""#));
    assert!(
        matches!(&keyless, Some(Err(e)) if e.contains("decisionApiKey (or MEMORY_DECISION_API_KEY) is required")),
        "{:?}",
        keyless.map(|r| r.map(|d| d.label))
    );
    let keyed = decision_check(&cfg(
        r#","decisionProvider":"openai","decisionApiKey":"k","decisionModel":"m-1""#,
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
    let c = cfg(&format!(r#","llmProvider":"{provider}""#));
    run_doctor_with(&c, &client(None), None, &opts, &h).await
}

#[tokio::test]
async fn a_ready_claude_backend_reports_its_binary_and_login() {
    let r = doctor_cli("claude", Ok(ready(true, true))).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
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
    assert!(r.err.contains(
        &"claude is not authenticated - extraction and maintenance cannot run".to_owned()
    ));
    let r = doctor_cli(
        "opencode",
        Err("opencode was not found on PATH; set opencodeExecutable to its full path".to_owned()),
    )
    .await;
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err.first().map(String::as_str),
        Some(
            "opencode CLI: opencode was not found on PATH; set opencodeExecutable to its full path"
        )
    );
    let r = doctor_cli("claude", Ok(ready(true, false))).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out
            .join("\n")
            .contains("warning: authenticated by API key")
    );
}

#[tokio::test]
async fn the_cli_check_only_runs_for_the_cli_backends() {
    assert!(cli_check(&cfg("")).await.is_none());
    assert!(cli_check(&cfg(r#","llmProvider":"codex""#)).await.is_none());
    let c = cfg(r#","llmProvider":"claude","claudeExecutable":"/nonexistent/claude""#);
    let r = cli_check(&c).await.unwrap_or_else(|| panic!("skipped"));
    assert!(
        r.err()
            .is_some_and(|e| e.ends_with("set claudeExecutable to its full path")),
    );
}
