#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bfm_core::js_json::JsonValue;
use bfm_service::config::{Config, parse_config};
use bfm_service::doctor::{ProbeError, ProbeRequest, ProbeResponse};

use super::*;
use crate::harness::plan::{InstallOpts, plan_for};

fn cfg(extra: &str) -> Config {
    let raw = format!(
        "data_dir = \"/tmp/nm-doctor-none\"\nembedding_api_key = \"sk\"\nllm_api_key = \"k\"\nembedding_driver = \"none\"\n{extra}"
    );
    let v = bfm_core::toml_json::parse(&raw).unwrap_or(JsonValue::Null);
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
        files.insert(t.path, t.contents);
    }
}

fn installed_files() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    install_into(&mut m, "claude-code");
    m.insert(
        format!("{HOME}/.bfm/harness.toml"),
        "version = 2\nurl = \"http://127.0.0.1:8081\"\nnamespace = \"default\"\n".to_owned(),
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
async fn a_default_run_makes_no_calls_and_marks_each_route_not_verified() {
    let h = probe(installed_files(), ok_answer());
    let r = run_doctor_with(&cfg(""), &DoctorOpts::default(), &h).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("provider: openai-compatible at https://api.openai.com/v1"),
        "{text}"
    );
    assert!(
        text.contains("extraction + judge openai/")
            && text.contains(": configured, not verified (run bfm doctor --verify)"),
        "{text}"
    );
    assert!(
        !text.contains("round-trip") && !text.contains("sustained rate"),
        "{text}"
    );
    assert!(
        text.contains("embeddings: disabled — recall falls back to lexical search alone"),
        "{text}"
    );
    assert!(text.contains("bridge reachability: http://127.0.0.1:8081/v1/namespaces answered 200; the bridge reaches namespace default"), "{text}");
    assert!(text.contains("bridge memories: http://127.0.0.1:8081/v1/memories?namespace=default answered 200 for namespace default"), "{text}");
}

#[tokio::test]
async fn a_keyless_public_endpoint_warns() {
    let raw = "data_dir = \"/tmp/nm-doctor-none\"\nembedding_api_key = \"sk\"\nembedding_driver = \"none\"\n";
    let v = bfm_core::toml_json::parse(raw).unwrap_or(JsonValue::Null);
    let c = match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    };
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        ..DoctorOpts::default()
    };
    let r = run_doctor_with(&c, &opts, &h).await;
    assert!(
        r.out
            .iter()
            .any(|l| l
                .starts_with("warning: no llm_api_key and api.openai.com is a public endpoint"))
    );
}

#[tokio::test]
async fn an_unrelated_cursor_hook_is_not_reported_as_memory() {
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
            .any(|line| line.starts_with("aclp hook (cursor):")),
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
        "BFM_NAMESPACE".to_owned(),
        "ambient-wrong-namespace".to_owned(),
    )]);
    let result = run_harness_doctor_with(&deps).await;
    assert_eq!(result.exit_code, 0, "{:?}", result.err);
}

#[tokio::test]
async fn an_openclaw_only_install_reaches_the_bridge_checks() {
    for harness in ["openclaw"] {
        let mut files = BTreeMap::new();
        install_into(&mut files, harness);
        files.insert(
            format!("{HOME}/.bfm/harness.toml"),
            "version = 2\nurl = \"http://127.0.0.1:8081\"\nnamespace = \"default\"\n".to_owned(),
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
                .any(|e| e.ends_with(&format!("Run: bfm install {harness}"))),
            "{:?}",
            r.err
        );
    }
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
    assert!(r.err[0].starts_with("bridge reachability: http://127.0.0.1:8081/v1/namespaces is unreachable - the server answered but the BFM service is not running"), "{:?}", r.err);
}

#[tokio::test]
async fn the_doctor_prints_the_resolved_route_of_each_job() {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        cli: Some(Ok(ready(true, true))),
        ..DoctorOpts::default()
    };
    let c =
        cfg("llm_provider = \"claude\"\nextraction_provider = \"openai\"\njudge_model = \"j1\"\n");
    let r = run_doctor_with(&c, &opts, &h).await;
    assert!(
        r.out.iter().any(|l| l.starts_with("extraction: openai (")),
        "{:?}",
        r.out
    );
    assert!(
        r.out.iter().any(|l| l == "judge: claude (j1)"),
        "{:?}",
        r.out
    );
    assert!(
        !r.err
            .iter()
            .any(|l| l.contains("cannot serve extraction tools")),
        "{:?}",
        r.err
    );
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
        cli: Some(cli),
        ..DoctorOpts::default()
    };
    let c = cfg(&format!("llm_provider = \"{provider}\"\n"));
    run_doctor_with(&c, &opts, &h).await
}

#[tokio::test]
async fn a_ready_claude_backend_reports_its_binary_and_login() {
    let r = doctor_cli("claude", Ok(ready(true, true))).await;
    assert_eq!(r.exit_code, 1);
    assert_eq!(r.err.len(), 1, "{:?}", r.err);
    assert!(
        r.err[0].contains("failed (incompatible): provider claude cannot serve extraction tools"),
        "{:?}",
        r.err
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

async fn doctor_codex(login: LoginStatus) -> CommandResult {
    let h = probe(installed_files(), ok_answer());
    let opts = DoctorOpts {
        login: Some(login),
        ..DoctorOpts::default()
    };
    let c = cfg("llm_provider = \"codex\"\n");
    run_doctor_with(&c, &opts, &h).await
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
async fn a_signed_out_codex_fails_and_a_signed_in_one_passes() {
    let r = doctor_codex(codex_login(false)).await;
    assert_eq!(r.exit_code, 1);
    let r = doctor_codex(codex_login(true)).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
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
        format!("{HOME}/.bfm/harness.toml"),
        "version = 2\nurl = \"http://127.0.0.1:8081\"\nnamespace = \"default\"\naclp_url = \"http://127.0.0.1:8082/aclp\"\n".to_owned(),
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
            && r.err[0].ends_with("Run: bfm install claude-code"),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn every_aclp_harness_is_checked_with_its_own_environment_path() {
    for harness in crate::harness::aclp::IDS {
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
            .any(|l| l.contains("aclp server: bfm is not registered")
                && l.contains("Run: bfm install claude-code")),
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
            .any(|l| l.contains("memory is not registered for claude-code")
                && l.contains("aclp server:")),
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
    let files = installed_files();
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
            .any(|l| l.contains("no ACLP hook is installed for any harness")),
        "{:?}",
        r.err
    );
}

#[tokio::test]
async fn missing_aclp_tooling_is_a_warning() {
    let files = installed_files();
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

#[tokio::test]
async fn a_legacy_harness_json_is_still_read_until_install_converts_it() {
    let mut files = installed_files();
    files.remove(&format!("{HOME}/.bfm/harness.toml"));
    files.insert(
        format!("{HOME}/.bfm/harness.json"),
        r#"{"version":2,"url":"http://127.0.0.1:8081","namespace":"default"}"#.to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, ok_answer())).await;
    assert!(!r.err.join("\n").contains("carries no url"), "{:?}", r.err);
}
