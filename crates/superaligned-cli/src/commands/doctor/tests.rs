use std::collections::BTreeMap;

use superaligned_engine::core::compat::{Env, env_of};

use super::*;
use crate::harness::plan::{InstallOpts, plan_for_env};

const HOME: &str = "/home/op";

fn norm(text: &str) -> String {
    text.replace('\\', "/")
}

fn probe_at(files: BTreeMap<String, String>, env: Env, now: DateTime<Utc>) -> HarnessProbe {
    let normalized: BTreeMap<String, String> =
        files.into_iter().map(|(k, v)| (norm(&k), v)).collect();
    HarnessProbe {
        home: HOME.to_owned(),
        env,
        read_text: Box::new(move |p| normalized.get(&norm(p)).cloned()),
        hook_version: Box::new(|_| Some(format!("aclp-hook {}", aclp_hooks::VERSION))),
        dir_exists: Box::new(|_| false),
        now,
    }
}

fn probe(files: BTreeMap<String, String>, env: Env) -> HarnessProbe {
    probe_at(files, env, Utc::now())
}

fn installed(harness: &str, env: &Env) -> BTreeMap<String, String> {
    let plan = plan_for_env(
        &InstallOpts {
            harness: harness.to_owned(),
            url: "http://127.0.0.1:8081".to_owned(),
            token: None,
            home: HOME.to_owned(),
            ..InstallOpts::default()
        },
        env,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    plan.targets
        .into_iter()
        .map(|t| (t.path, t.contents))
        .collect()
}

#[test]
fn a_default_run_checks_mcp_registration() {
    let env = Env::new();
    let r = run_harness_doctor_with(&probe(installed("claude-code", &env), env));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("mcp server (claude-code): superaligned in /home/op/.claude.json"),
        "{text}"
    );
}

#[test]
fn every_harness_registration_is_found() {
    let env = env_of([
        ("CODEX_HOME", "/home/op/custom-codex"),
        ("XDG_CONFIG_HOME", "/home/op/custom-xdg"),
    ]);
    assert_eq!(crate::harness::plan::HARNESS_IDS.len(), 24);
    for h in crate::harness::plan::HARNESS_IDS {
        let r = run_harness_doctor_with(&probe(installed(h, &env), env.clone()));
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        assert!(
            r.out
                .iter()
                .any(|l| l.starts_with(&format!("mcp server ({h}): superaligned in "))),
            "{h}: {:?}",
            r.out
        );
    }
}

#[test]
fn legacy_bfm_and_memory_registrations_are_recognized() {
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.claude.json".to_owned(),
        r#"{"mcpServers":{"bfm":{"type":"stdio","command":"/opt/bin/bfm","args":["mcp-bridge"]}}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.cursor/mcp.json".to_owned(),
        r#"{"mcpServers":{"memory":{"type":"stdio","command":"/opt/bin/memory","args":["mcp-bridge"]}}}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, Env::new()));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("mcp server (claude-code): bfm in /home/op/.claude.json"),
        "{text}"
    );
    assert!(
        text.contains("mcp server (cursor): memory in /home/op/.cursor/mcp.json"),
        "{text}"
    );
}

#[test]
fn no_mcp_registration_names_the_fix() {
    let r = run_harness_doctor_with(&probe(BTreeMap::new(), Env::new()));
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err,
        [
            "mcp server: superaligned is not registered with any agent. Run: superaligned connect claude-code"
        ]
    );
}

#[test]
fn doctor_handles_help_and_rejects_unknown_flags() {
    assert!(check_args(&[]).is_none());
    assert!(check_args(&crate::args::strs(&["--fix"])).is_none());
    assert!(check_args(&crate::args::strs(&["--json"])).is_none());
    assert!(check_args(&crate::args::strs(&["--fix", "--json"])).is_none());

    let help = check_args(&crate::args::strs(&["--help"])).unwrap_or_else(|| panic!("help"));
    assert_eq!(help.exit_code, 0);
    assert!(help.out.join("\n").contains("superaligned doctor"));

    let short = check_args(&crate::args::strs(&["-h"])).unwrap_or_else(|| panic!("-h"));
    assert_eq!(short.exit_code, 0);

    let bad = check_args(&crate::args::strs(&["--bogus"])).unwrap_or_else(|| panic!("bad flag"));
    assert_eq!(bad.exit_code, 1);
    assert!(bad.err[0].contains("unknown flag: --bogus"));

    let pos = check_args(&crate::args::strs(&["extra"])).unwrap_or_else(|| panic!("extra arg"));
    assert_eq!(pos.exit_code, 1);
    assert!(pos.err[0].contains("unexpected argument: extra"));
}

#[test]
fn doctor_reports_aclp_hooks_and_registry_and_flags_missing_token_credentials() {
    let env = Env::new();
    let mut files = installed("claude-code", &env);
    files.insert(
        "/home/op/.claude/settings.json".to_owned(),
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook claude-code UserPromptSubmit"}]}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, env.clone()));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = norm(&r.out.join("\n"));
    assert!(
        text.contains("mcp server (claude-code): superaligned in /home/op/.claude.json"),
        "{text}"
    );
    assert!(
        text.contains("aclp hook (claude-code): /home/op/.claude/settings.json"),
        "{text}"
    );
    assert!(
        text.contains("aclp registry (superaligned): http://127.0.0.1:8788/aclp (claude-code)"),
        "{text}"
    );
    assert!(
        text.contains("aclp hook log: /home/op/.config/aclp/hook.log"),
        "{text}"
    );

    let mut hermes_only = BTreeMap::new();
    hermes_only.insert(
        "/home/op/.hermes/plugins/aclp/plugin.yaml".to_owned(),
        "name: aclp\n# Managed by aclp\n".to_owned(),
    );
    hermes_only.insert(
        "/home/op/.hermes/plugins/aclp/__init__.py".to_owned(),
        "# Managed by aclp\n".to_owned(),
    );
    hermes_only.insert(
        "/home/op/.hermes/config.yaml".to_owned(),
        "plugins:\n  enabled:\n    - aclp\nmcp_servers:\n  superaligned:\n    url: http://127.0.0.1:8787/mcp\n".to_owned(),
    );
    hermes_only.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["hermes"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"token"}}]}"#
            .to_owned(),
    );
    let missing_cred = run_harness_doctor_with(&probe(hermes_only.clone(), env.clone()));
    assert_eq!(missing_cred.exit_code, 1);
    assert!(
        missing_cred
            .err
            .iter()
            .any(|l| l.contains("credential missing")),
        "{:?}",
        missing_cred.err
    );

    hermes_only.insert(
        "/home/op/.config/aclp/credentials.json".to_owned(),
        r#"{"superaligned":"{\"accessToken\":\"tok-ok\"}"}"#.to_owned(),
    );
    let ok_hermes = run_harness_doctor_with(&probe(hermes_only, env));
    assert_eq!(ok_hermes.exit_code, 0, "{:?}", ok_hermes.err);
    let hermes_text = ok_hermes.out.join("\n");
    assert!(hermes_text.contains("aclp hook (hermes):"), "{hermes_text}");
    assert!(
        hermes_text.contains("aclp registry (superaligned): http://127.0.0.1:8788/aclp (hermes)"),
        "{hermes_text}"
    );
}

#[test]
fn doctor_warns_about_legacy_commands_stale_binary_and_runtime_dir() {
    let env = Env::new();
    let mut files = installed("claude-code", &env);
    files.insert(
        "/home/op/.claude/settings.json".to_owned(),
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/node /home/op/.config/aclp/runtime/aclp-hook.js claude-code Stop"}]}]}}"#
            .to_owned(),
    );
    let mut deps = probe(files, env);
    deps.hook_version = Box::new(|_| Some("aclp-hook 0.0.1".to_owned()));
    deps.dir_exists = Box::new(|p| norm(p) == "/home/op/.config/aclp/runtime");
    let text = norm(&run_harness_doctor_with(&deps).out.join("\n"));
    assert!(
        text.contains("warning: aclp hook (claude-code) still uses a legacy command in /home/op/.claude/settings.json"),
        "{text}"
    );
    assert!(
        text.contains("warning: aclp hook binary is 0.0.1 but this superaligned is"),
        "{text}"
    );
    assert!(
        text.contains("warning: legacy aclp runtime directory /home/op/.config/aclp/runtime"),
        "{text}"
    );

    let ok = run_harness_doctor_with(&probe(installed("claude-code", &Env::new()), Env::new()));
    let ok_text = ok.out.join("\n");
    assert!(ok_text.contains("aclp hook binary: "), "{ok_text}");
    assert!(!ok_text.contains("legacy"), "{ok_text}");
}

#[test]
fn doctor_flags_mcp_without_aclp_hook_and_uncovered_registry_harness() {
    let env = Env::new();
    let mut files = installed("antigravity", &env);
    files.extend(installed("zed", &env));
    files.extend(installed("plasma", &env));

    let mcp_only = run_harness_doctor_with(&probe(files.clone(), env.clone()));
    assert_eq!(mcp_only.exit_code, 0, "{:?}", mcp_only.err);
    let mcp_text = mcp_only.out.join("\n");
    assert!(
        mcp_text.contains(
            "warning: mcp server (antigravity) has no aclp hook installed (run: superaligned connect antigravity)"
        ),
        "{mcp_text}"
    );
    assert!(
        !mcp_text.contains("warning: mcp server (zed)"),
        "MCP-only harness zed must not warn: {mcp_text}"
    );
    assert!(
        !mcp_text.contains("warning: mcp server (plasma)"),
        "MCP-only harness plasma must not warn: {mcp_text}"
    );

    files.insert(
        "/home/op/.gemini/config/hooks.json".to_owned(),
        r#"{"aclp":{"PreInvocation":[{"type":"command","command":"superaligned hook antigravity PreInvocation","timeout":15}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let uncovered = run_harness_doctor_with(&probe(files.clone(), env.clone()));
    assert_eq!(uncovered.exit_code, 0, "{:?}", uncovered.err);
    let uncovered_text = uncovered.out.join("\n");
    assert!(
        !uncovered_text.contains("warning: mcp server (antigravity) has no aclp hook installed"),
        "{uncovered_text}"
    );
    assert!(
        uncovered_text.contains("warning: aclp hook (antigravity) is not covered by any server in"),
        "{uncovered_text}"
    );

    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code","antigravity"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let covered = run_harness_doctor_with(&probe(files.clone(), env.clone()));
    assert_eq!(covered.exit_code, 0, "{:?}", covered.err);
    let covered_text = covered.out.join("\n");
    assert!(!covered_text.contains("warning:"), "{covered_text}");

    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":"all","events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let wildcard = run_harness_doctor_with(&probe(files, env));
    assert_eq!(wildcard.exit_code, 0, "{:?}", wildcard.err);
    assert!(
        !wildcard.out.join("\n").contains("warning:"),
        "{:?}",
        wildcard.out
    );
}

#[test]
fn doctor_reports_installed_managed_harness_instructions() {
    let env = Env::new();
    let mut files = installed("claude-code", &env);
    files.insert(
        "/home/op/.claude/rules/superaligned.md".to_owned(),
        crate::harness::instructions::standalone_markdown(),
    );
    files.insert(
        "/home/op/.codex/AGENTS.md".to_owned(),
        crate::harness::instructions::fenced_block(),
    );
    let r = run_harness_doctor_with(&probe(files, env));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = norm(&r.out.join("\n"));
    assert!(
        text.contains("instructions (claude-code): /home/op/.claude/rules/superaligned.md"),
        "{text}"
    );
    assert!(
        text.contains("instructions (codex): /home/op/.codex/AGENTS.md"),
        "{text}"
    );
}

#[test]
fn doctor_recognizes_native_superaligned_openclaw_plugin_entry() {
    let env = Env::new();
    let mut files = installed("openclaw", &env);
    files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{
  "mcp": {
    "servers": {
      "superaligned": { "transport": "streamable-http", "url": "http://127.0.0.1:8787/mcp" }
    }
  },
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "superaligned": { "enabled": true, "config": { "mode": "exclusive" } }
    }
  }
}"#
        .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["openclaw"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, env));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = norm(&r.out.join("\n"));
    assert!(
        text.contains("aclp hook (openclaw): /home/op/.openclaw/openclaw.json"),
        "{text}"
    );
    assert!(!text.contains("partial"), "{text}");
    assert!(!text.contains("warning:"), "{text}");
}

#[test]
fn doctor_warns_when_native_openclaw_and_legacy_aclp_coexist() {
    let env = Env::new();
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "superaligned": { "enabled": true, "config": { "mode": "exclusive" } },
      "aclp": { "enabled": true }
    }
  }
}"#
        .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["openclaw"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );

    let mut deps = probe(files.clone(), env.clone());
    deps.dir_exists = Box::new(|p| norm(p) == "/home/op/.openclaw/extensions/aclp");
    let both = run_harness_doctor_with(&deps);
    assert_eq!(both.exit_code, 0, "{:?}", both.err);
    let both_text = norm(&both.out.join("\n"));
    assert!(
        both_text.contains("warning: openclaw has native @superaligned/openclaw enabled alongside legacy aclp extension"),
        "{both_text}"
    );
    assert!(
        both_text.contains("plugins.entries.aclp in /home/op/.openclaw/openclaw.json"),
        "{both_text}"
    );
    assert!(
        both_text.contains("/home/op/.openclaw/extensions/aclp"),
        "{both_text}"
    );
    assert!(both_text.contains("double-register"), "{both_text}");

    let mut ext_only_files = BTreeMap::new();
    ext_only_files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "superaligned": { "enabled": true }
    }
  }
}"#
        .to_owned(),
    );
    ext_only_files.insert(
        "/home/op/.openclaw/extensions/aclp/index.js".to_owned(),
        "export default {};\n".to_owned(),
    );
    ext_only_files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["openclaw"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let ext_only = run_harness_doctor_with(&probe(ext_only_files, env));
    assert_eq!(ext_only.exit_code, 0, "{:?}", ext_only.err);
    let ext_text = norm(&ext_only.out.join("\n"));
    assert!(
        ext_text.contains("warning: openclaw has native @superaligned/openclaw enabled alongside legacy aclp extension (/home/op/.openclaw/extensions/aclp)"),
        "{ext_text}"
    );
}

#[test]
fn doctor_skips_hook_binary_check_when_only_native_openclaw_is_installed() {
    let env = Env::new();
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{"plugins":{"slots":{"memory":"superaligned"},"entries":{"superaligned":{"enabled":true}}}}"#
            .to_owned(),
    );
    let mut deps = probe(files.clone(), env.clone());
    deps.hook_version = Box::new(|_| None);
    let text = norm(&run_harness_doctor_with(&deps).out.join("\n"));
    assert!(text.contains("aclp hook (openclaw)"), "{text}");
    assert!(!text.contains("aclp hook binary"), "{text}");

    files.insert(
        "/home/op/.claude/settings.json".to_owned(),
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook claude-code UserPromptSubmit"}]}]}}"#
            .to_owned(),
    );
    let mut deps = probe(files, env);
    deps.hook_version = Box::new(|_| None);
    let text = norm(&run_harness_doctor_with(&deps).out.join("\n"));
    assert!(
        text.contains("warning: aclp hook binary not found or not runnable"),
        "{text}"
    );
}

#[tokio::test]
async fn storage_probe_reports_a_missing_schema_without_creating_it() {
    let Some(url) = superaligned_engine::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL")
    else {
        eprintln!("doctor storage test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return;
    };
    let schema = format!("test_doctor_{}", uuid::Uuid::new_v4().simple());
    let sep = if url.contains('?') { '&' } else { '?' };
    let dsn = format!("{url}{sep}schema={schema}");
    let cfg = superaligned_engine::service::config::parse_config(
        &serde_json::json!({ "database_url": dsn }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let r = storage::report(&cfg, "/nonexistent-home", false).await;
    assert!(r.out.is_empty(), "{:?}", r.out);
    assert!(
        r.err
            .iter()
            .any(|e| e.contains(&format!("schema \"{schema}\" is missing"))),
        "{:?}",
        r.err
    );
    let (_, ver) = superaligned_engine::store::postgres::read_schema_version(&dsn)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ver, None);
}

#[tokio::test]
async fn server_report_checks_local_health_endpoint() {
    let ok_srv = crate::commands::test_http::serve(|req| {
        if req.starts_with("GET /v1/health ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let healthy = server_report_at(&ok_srv.url).await;
    assert_eq!(healthy, format!("server: healthy at {}", ok_srv.url));

    let err_srv = crate::commands::test_http::serve(|_| (503, "{}".to_owned())).await;
    let unhealthy = server_report_at(&err_srv.url).await;
    assert!(
        unhealthy.contains("server: HTTP 503") && unhealthy.contains("/v1/health"),
        "{unhealthy}"
    );

    let down = server_report_at("http://127.0.0.1:1").await;
    assert!(
        down.contains("server: not reachable at http://127.0.0.1:1/v1/health")
            && down.contains("superaligned start --here"),
        "{down}"
    );
}

#[test]
fn doctor_flags_hooked_harness_missing_mcp_and_skips_native_openclaw() {
    let env = Env::new();
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.claude/settings.json".to_owned(),
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook claude-code UserPromptSubmit"}]}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{"plugins":{"slots":{"memory":"superaligned"},"entries":{"superaligned":{"enabled":true}}}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code","openclaw"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, env));
    assert_eq!(r.exit_code, 1, "{:?}", r.err);
    let err_text = r.err.join("\n");
    assert!(
        err_text.contains("mcp server (claude-code): missing matching MCP entry"),
        "{err_text}"
    );
    assert!(!err_text.contains("openclaw"), "{err_text}");

    let report = build_report(&r, &[]);
    assert!(!report.ok);
    assert!(
        report.checks.iter().any(|c| c.name == "mcp_missing"
            && c.status == "fail"
            && c.harness.as_deref() == Some("claude-code")),
        "{report:?}"
    );
}

#[test]
fn doctor_detects_stale_managed_rules_across_formats() {
    let env = Env::new();
    let mut files = installed("claude-code", &env);
    files.insert(
        "/home/op/.claude/rules/superaligned.md".to_owned(),
        "<!-- managed by superaligned -->\n\n# Old Rules\n".to_owned(),
    );
    files.insert(
        "/home/op/.cursor/rules/superaligned.mdc".to_owned(),
        "---\ndescription: old\nalwaysApply: true\n---\n\n<!-- managed by superaligned -->\n\n# Old\n".to_owned(),
    );
    files.insert(
        "/home/op/.codex/AGENTS.md".to_owned(),
        "# My custom header\n\n<!-- superaligned:start -->\n<!-- managed by superaligned -->\n\n# Old\n<!-- superaligned:end -->\n".to_owned(),
    );
    files.insert(
        "/home/op/.gemini/config/plugins/superaligned/rules/AGENTS.md".to_owned(),
        crate::harness::instructions::standalone_markdown(),
    );
    let r = run_harness_doctor_with(&probe(files, env));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = norm(&r.out.join("\n"));
    assert!(
        text.contains("warning: stale managed instructions (claude-code)"),
        "{text}"
    );
    assert!(
        text.contains("warning: stale managed instructions (cursor)"),
        "{text}"
    );
    assert!(
        text.contains("warning: stale managed instructions (codex)"),
        "{text}"
    );
    assert!(
        !text.contains("stale managed instructions (antigravity)"),
        "{text}"
    );

    let report = build_report(&r, &[]);
    assert_eq!(
        report
            .checks
            .iter()
            .filter(|c| c.name == "stale_rules" && c.status == "warn")
            .count(),
        3,
        "{report:?}"
    );
}

#[test]
fn doctor_scans_hook_log_for_silent_and_recently_failed_hooks_and_checks_codex_features() {
    let env = Env::new();
    let now = DateTime::parse_from_rfc3339("2027-01-02T12:00:00Z")
        .unwrap_or_else(|e| panic!("{e}"))
        .to_utc();
    let mut files = installed("claude-code", &env);
    files.extend(installed("cursor", &env));
    files.extend(installed("codex", &env));
    files.insert(
        "/home/op/.claude/settings.json".to_owned(),
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook claude-code UserPromptSubmit"}]}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.cursor/hooks.json".to_owned(),
        r#"{"hooks":{"beforeSubmitPrompt":[{"command":"superaligned hook cursor beforeSubmitPrompt"}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.codex/hooks.json".to_owned(),
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook codex UserPromptSubmit"}]}]}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.openclaw/openclaw.json".to_owned(),
        r#"{"plugins":{"slots":{"memory":"superaligned"},"entries":{"superaligned":{"enabled":true}}}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/servers.json".to_owned(),
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code","cursor","codex","openclaw"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.config/aclp/hook.log".to_owned(),
        concat!(
            r#"{"timestamp":"2027-01-02T11:30:00Z","harness":"claude-code","event":"UserPromptSubmit","server":"superaligned","durationMs":12,"outcome":"ok","error":null}"#, "\n",
            r#"{"timestamp":"2027-01-02T11:45:00Z","harness":"cursor","event":"beforeSubmitPrompt","server":"superaligned","durationMs":20,"outcome":"failed","error":"connection refused"}"#, "\n",
            r#"{"timestamp":"2026-12-30T00:00:00Z","harness":"claude-code","event":"UserPromptSubmit","server":"superaligned","durationMs":10,"outcome":"failed","error":"old error"}"#, "\n"
        )
        .to_owned(),
    );

    let r = run_harness_doctor_with(&probe_at(files.clone(), env.clone(), now));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = norm(&r.out.join("\n"));
    assert!(
        text.contains("warning: aclp hook (codex) has 0 events in"),
        "{text}"
    );
    assert!(
        text.contains("warning: aclp hook (cursor) had 1 failure(s) in the last 24h")
            && text.contains("connection refused"),
        "{text}"
    );
    assert!(
        !text.contains("warning: aclp hook (claude-code)"),
        "claude-code had only ok + old failure: {text}"
    );
    assert!(
        !text.contains("aclp hook (openclaw) has 0 events"),
        "openclaw native plugin must be skipped: {text}"
    );
    assert!(
        text.contains(
            "warning: codex hook feature is disabled or missing ([features] hooks = true)"
        ),
        "{text}"
    );

    let codex_disabled = format!(
        "{}\n[features]\nhooks = false\n",
        files
            .get("/home/op/.codex/config.toml")
            .cloned()
            .unwrap_or_default()
    );
    files.insert("/home/op/.codex/config.toml".to_owned(), codex_disabled);
    let disabled = run_harness_doctor_with(&probe_at(files.clone(), env.clone(), now));
    assert!(
        disabled
            .out
            .join("\n")
            .contains("codex hook feature is disabled or missing"),
        "{:?}",
        disabled.out
    );

    let codex_enabled = format!(
        "{}\n[features]\nhooks = true\n",
        installed("codex", &env)
            .get("/home/op/.codex/config.toml")
            .cloned()
            .unwrap_or_default()
    );
    files.insert("/home/op/.codex/config.toml".to_owned(), codex_enabled);
    let enabled = run_harness_doctor_with(&probe_at(files.clone(), env.clone(), now));
    assert!(
        !enabled
            .out
            .join("\n")
            .contains("codex hook feature is disabled or missing"),
        "{:?}",
        enabled.out
    );

    let codex_legacy = format!(
        "{}\n[features]\ncodex_hooks = true\n",
        installed("codex", &env)
            .get("/home/op/.codex/config.toml")
            .cloned()
            .unwrap_or_default()
    );
    files.insert("/home/op/.codex/config.toml".to_owned(), codex_legacy);
    let legacy = run_harness_doctor_with(&probe_at(files, env, now));
    assert!(
        !legacy
            .out
            .join("\n")
            .contains("codex hook feature is disabled or missing"),
        "{:?}",
        legacy.out
    );
}

#[tokio::test]
async fn doctor_probes_remote_mcp_endpoints_for_auth_and_reachability_without_leaking_tokens() {
    let secret = "sk-doctor-secret-token-99";
    let ok_srv = crate::commands::test_http::serve(move |req| {
        if !req
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {secret}"))
        {
            return (401, r#"{"error":"unauthorized"}"#.to_owned());
        }
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        let id = rpc.get("id").cloned().unwrap_or(serde_json::json!(1));
        (
            200,
            serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}}).to_string(),
        )
    })
    .await;
    let srv_401 = crate::commands::test_http::serve(move |_| {
        (
            401,
            format!(r#"{{"error":{{"message":"invalid Bearer {secret}"}}}}"#),
        )
    })
    .await;
    let srv_403 =
        crate::commands::test_http::serve(|_| (403, r#"{"error":"forbidden"}"#.to_owned())).await;

    let env = Env::new();
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.claude.json".to_owned(),
        format!(
            r#"{{"mcpServers":{{"superaligned":{{"type":"http","url":"{}/mcp","headers":{{"Authorization":"Bearer {secret}"}}}}}}}}"#,
            ok_srv.url
        ),
    );
    files.insert(
        "/home/op/.cursor/mcp.json".to_owned(),
        format!(
            r#"{{"mcpServers":{{"superaligned":{{"url":"{}/mcp","headers":{{"Authorization":"Bearer {secret}"}}}}}}}}"#,
            ok_srv.url
        ),
    );
    files.insert(
        "/home/op/.config/opencode/opencode.json".to_owned(),
        format!(
            r#"{{"mcp":{{"servers":{{"superaligned":{{"type":"remote","url":"{}/mcp"}}}}}}}}"#,
            srv_401.url
        ),
    );
    files.insert(
        "/home/op/.codex/config.toml".to_owned(),
        format!(
            "[mcp_servers.superaligned]\nurl = \"{}/mcp\"\n[mcp_servers.superaligned.http_headers]\nAuthorization = \"Bearer {secret}\"\n",
            srv_403.url
        ),
    );
    files.insert(
        "/home/op/.hermes/config.yaml".to_owned(),
        "mcp_servers:\n  superaligned:\n    url: http://127.0.0.1:1/mcp\n".to_owned(),
    );

    let eps = harness::remote_mcp_endpoints(HOME, &env, &|p| files.get(&norm(p)).cloned());
    assert_eq!(
        eps.len(),
        4,
        "claude-code and cursor share one endpoint: {eps:?}"
    );

    let (out, err) =
        check_remote_mcp_endpoints(HOME, &env, &|p| files.get(&norm(p)).cloned()).await;
    let out_text = out.join("\n");
    let err_text = err.join("\n");
    assert!(
        out_text.contains(&ok_srv.url)
            && out_text.contains("claude-code, cursor")
            && out_text.contains(": ok"),
        "{out_text}"
    );
    assert!(
        err_text.contains(&srv_401.url)
            && err_text.contains("auth failed")
            && err_text.contains("401"),
        "{err_text}"
    );
    assert!(
        err_text.contains(&srv_403.url)
            && err_text.contains("auth failed")
            && err_text.contains("403"),
        "{err_text}"
    );
    assert!(
        err_text.contains("http://127.0.0.1:1/mcp") && err_text.contains("unreachable"),
        "{err_text}"
    );
    assert!(
        !out_text.contains(secret),
        "secret leaked in out: {out_text}"
    );
    assert!(
        !err_text.contains(secret),
        "secret leaked in err: {err_text}"
    );
}

#[tokio::test]
async fn doctor_json_and_fix_are_idempotent_on_real_home() {
    let dir = std::env::temp_dir().join(format!(
        "sa-doctor-fix-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let home = dir.to_string_lossy().into_owned();
    let stub = crate::commands::test_http::serve(|req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        let id = rpc.get("id").cloned().unwrap_or(serde_json::json!(1));
        (
            200,
            serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}}).to_string(),
        )
    })
    .await;

    let write = |rel: &str, body: &str| {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&p, body).unwrap_or_else(|e| panic!("{e}"));
    };
    write(
        ".superaligned/worker.toml",
        &format!("server_url = \"{}\"\naclp_port = 1\n", stub.url),
    );
    write(
        ".claude/settings.json",
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook claude-code UserPromptSubmit"}]}]}}"#,
    );
    write(
        ".claude/rules/superaligned.md",
        "<!-- managed by superaligned -->\n\n# Stale rules\n",
    );
    write(
        ".codex/hooks.json",
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"superaligned hook codex UserPromptSubmit"}]}]}}"#,
    );
    write(".codex/config.toml", "model = \"o3\"\n");
    write(
        ".config/aclp/servers.json",
        r#"{"version":1,"servers":[{"name":"superaligned","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code","codex"],"events":["input.submitted"],"requests":["input.submitted"],"auth":{"type":"none"}}]}"#,
    );

    let sys = Sys {
        home: home.clone(),
        cwd: home.clone(),
        env: Env::new(),
    };

    let before = run_harness_doctor_cli(&crate::args::strs(&["--json"]), &sys).await;
    assert_eq!(before.exit_code, 1);
    let before_doc: serde_json::Value =
        serde_json::from_str(&before.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(before_doc["ok"], false);
    assert!(
        before_doc["checks"].as_array().is_some_and(|arr| arr
            .iter()
            .any(|c| c["name"] == "mcp_missing" && c["harness"] == "claude-code")),
        "{before_doc}"
    );
    assert!(
        before_doc["checks"].as_array().is_some_and(|arr| arr
            .iter()
            .any(|c| c["name"] == "stale_rules" && c["harness"] == "claude-code")),
        "{before_doc}"
    );

    let fixed_res = run_harness_doctor_cli(&crate::args::strs(&["--fix", "--json"]), &sys).await;
    let fixed_doc: serde_json::Value =
        serde_json::from_str(&fixed_res.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        fixed_doc["fixed"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "{fixed_doc}"
    );
    let claude_rules =
        std::fs::read_to_string(dir.join(".claude/rules/superaligned.md")).unwrap_or_default();
    assert_eq!(
        claude_rules,
        crate::harness::instructions::standalone_markdown()
    );
    assert!(
        dir.join(".claude.json").exists(),
        "missing claude MCP should be reinstalled"
    );
    let codex_cfg = std::fs::read_to_string(dir.join(".codex/config.toml")).unwrap_or_default();
    assert!(codex_cfg.contains("hooks = true"), "{codex_cfg}");
    assert!(
        !fixed_doc["checks"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|c| c["name"] == "mcp_missing")),
        "{fixed_doc}"
    );
    assert!(
        !fixed_doc["checks"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|c| c["name"] == "stale_rules")),
        "{fixed_doc}"
    );

    let second = run_harness_doctor_cli(&crate::args::strs(&["--fix", "--json"]), &sys).await;
    let second_doc: serde_json::Value =
        serde_json::from_str(&second.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        second_doc.get("fixed").is_none_or(|v| {
            v.as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|i| i.as_str().is_some_and(|s| s.contains("aclp hook binary")))
            })
        }),
        "second --fix must be idempotent: {second_doc}"
    );
    assert_eq!(second_doc["ok"], true, "{second_doc}");

    let _ = std::fs::remove_dir_all(&dir);
}
