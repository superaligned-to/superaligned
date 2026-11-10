use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use memory_service::env_compat::Env;

use super::*;
use crate::harness::aclp_cli::{Hook, Row, Scope};

const HOME: &str = "/home/op";
const NODE: &str = "/opt/node/bin/node";
const RUNTIME: &str = "/home/op/.config/aclp/runtime";

type Calls = Arc<Mutex<Vec<(String, String, Vec<(String, String)>)>>>;

fn line(h: &str, e: &str) -> String {
    format!("'{NODE}' '{RUNTIME}/aclp-hook.js' {h} {e}")
}

fn grouped(h: &str, events: &[&str]) -> String {
    let body: Vec<String> = events
        .iter()
        .map(|e| {
            format!(
                r#""{e}":[{{"hooks":[{{"type":"command","command":{},"timeout":5}}]}}]"#,
                serde_json::Value::String(line(h, e))
            )
        })
        .collect();
    format!(r#"{{"hooks":{{{}}}}}"#, body.join(","))
}

fn registry() -> String {
    r#"{"version":1,"servers":[
        {"name":"other","endpoint":"https://x.test/aclp","harnesses":"all","events":[],"requests":[],"auth":{"type":"oauth"}},
        {"name":"memory","endpoint":"http://127.0.0.1:8788/aclp","harnesses":["claude-code"],"events":["session.started"],"requests":["input.submitted"],"auth":{"type":"none"}}
    ]}"#
        .to_owned()
}

fn aclp(installed: &[&str]) -> Aclp {
    Aclp {
        hooks: Ok(installed
            .iter()
            .map(|h| Hook {
                harness: (*h).to_owned(),
                installed: true,
            })
            .collect()),
        servers: Ok(vec![Row {
            name: "memory".to_owned(),
            endpoint: "http://127.0.0.1:8788/aclp".to_owned(),
            harnesses: Scope::All,
            events: vec!["session.started".to_owned()],
        }]),
    }
}

fn files(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn spawned(code: i32, stdout: &str, stderr: &str) -> Spawned {
    Spawned {
        code: Some(code),
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        ms: 7,
        timed_out: false,
    }
}

fn probe(
    installed: &[&str],
    fs: BTreeMap<String, String>,
    health: Option<&str>,
    reply: impl Fn(&Spawn) -> Spawned + Send + Sync + 'static,
    prompt: bool,
) -> (Probe, Calls, Arc<Mutex<Vec<String>>>) {
    let calls: Calls = Arc::default();
    let seen = Arc::clone(&calls);
    let staged: Arc<Mutex<Vec<String>>> = Arc::default();
    let stage = Arc::clone(&staged);
    let health = health.map(str::to_owned);
    let existing: Vec<String> = fs.keys().cloned().collect();
    let p = Probe {
        home: HOME.to_owned(),
        env: Env::new(),
        read: Box::new(move |p| fs.get(p).cloned()),
        exists: Box::new(move |p| existing.iter().any(|f| f == p)),
        aclp: aclp(installed),
        spawn: Box::new(move |s| {
            seen.lock().unwrap_or_else(|e| e.into_inner()).push((
                s.cmd.clone(),
                s.stdin.clone(),
                s.env.clone(),
            ));
            reply(s)
        }),
        scratch: Box::new(move |reg| {
            stage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(reg.to_owned());
            let h = health.clone();
            Ok(Scratch {
                dir: "/scratch".to_owned(),
                health: Box::new(move || h.clone()),
                guard: Box::new(()),
            })
        }),
        prompt,
    };
    (p, calls, staged)
}

const OK: &str = r#"{"memory":{"at":"2026-11-10T10:00:00Z","ok":true}}"#;

fn claude_files() -> BTreeMap<String, String> {
    files(&[
        (
            "/home/op/.claude/settings.json",
            grouped("claude-code", &["SessionStart", "UserPromptSubmit"]),
        ),
        ("/home/op/.config/aclp/servers.json", registry()),
    ])
}

#[test]
fn a_delivered_session_start_is_ok_and_runs_the_exact_command_in_an_isolated_config() {
    let (p, calls, staged) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| spawned(0, "", ""),
        false,
    );

    let r = run(&p);

    assert!(r.err.is_empty(), "{:?}", r.err);
    assert!(
        r.out
            .iter()
            .any(|l| l.starts_with("hook probe (claude-code): ok")),
        "{:?}",
        r.out
    );
    let calls = calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, line("claude-code", "SessionStart"));
    assert!(
        calls[0].1.contains("\"session_id\":\"doctor-probe-"),
        "{}",
        calls[0].1
    );
    assert!(!calls[0].1.contains("prompt"));
    assert_eq!(
        calls[0].2,
        vec![("ACLP_CONFIG_DIR".to_owned(), "/scratch".to_owned())]
    );
    let staged = staged.lock().unwrap_or_else(|e| e.into_inner());
    assert!(staged[0].contains("\"memory\"") && !staged[0].contains("other"));
}

#[test]
fn nothing_delivered_is_a_failure() {
    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        None,
        |_| spawned(0, "", ""),
        false,
    );

    let r = run(&p);

    assert!(
        r.err
            .iter()
            .any(|l| l.contains("claude-code") && l.contains("nothing was delivered")),
        "{:?}",
        r.err
    );
}

#[test]
fn a_failed_delivery_reports_its_error() {
    let h = r#"{"memory":{"at":"t","ok":false,"error":"connect ECONNREFUSED"}}"#;
    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        Some(h),
        |_| spawned(0, "", ""),
        false,
    );

    let r = run(&p);

    assert!(
        r.err.iter().any(|l| l.contains("ECONNREFUSED")),
        "{:?}",
        r.err
    );
}

#[test]
fn a_hook_that_fails_open_with_a_message_is_a_failure() {
    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| spawned(0, "", "aclp-hook: boom\n"),
        false,
    );

    let r = run(&p);

    assert!(
        r.err.iter().any(|l| l.contains("aclp-hook: boom")),
        "{:?}",
        r.err
    );
}

#[test]
fn a_nonzero_exit_and_a_timeout_fail() {
    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| spawned(3, "", "bad\n"),
        false,
    );
    let r = run(&p);
    assert!(
        r.err.iter().any(|l| l.contains("exit 3: bad")),
        "{:?}",
        r.err
    );

    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| Spawned {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            ms: 10_000,
            timed_out: true,
        },
        false,
    );
    let r = run(&p);
    assert!(r.err.iter().any(|l| l.contains("timed out")), "{:?}", r.err);
}

#[test]
fn a_config_without_the_aclp_hook_names_the_fix() {
    let fs = files(&[
        (
            "/home/op/.claude/settings.json",
            r#"{"hooks":{}}"#.to_owned(),
        ),
        ("/home/op/.config/aclp/servers.json", registry()),
    ]);
    let (p, ..) = probe(
        &["claude-code"],
        fs,
        Some(OK),
        |_| spawned(0, "", ""),
        false,
    );

    let r = run(&p);

    assert!(
        r.err
            .iter()
            .any(|l| l.contains("memory install claude-code")),
        "{:?}",
        r.err
    );
}

#[test]
fn the_prompt_probe_reports_returned_context_per_harness_shape() {
    let ctx = r#"{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"a fact\n"}}"#;
    let (p, calls, _) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        move |s| {
            if s.stdin.contains("prompt") {
                spawned(0, ctx, "")
            } else {
                spawned(0, "", "")
            }
        },
        true,
    );

    let r = run(&p);

    assert!(r.err.is_empty(), "{:?}", r.err);
    assert!(
        r.out
            .iter()
            .any(|l| l.contains("UserPromptSubmit in 7 ms, context 7 B")),
        "{:?}",
        r.out
    );
    assert!(
        r.out
            .iter()
            .any(|l| l.starts_with("warning: hook probe --with-prompt"))
    );
    let calls = calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(calls.len(), 2);
    assert!(calls[1].1.contains("memory doctor hook probe"));
}

#[test]
fn an_empty_prompt_answer_is_reported_but_is_not_a_failure() {
    let (p, ..) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| spawned(0, "", ""),
        true,
    );

    let r = run(&p);

    assert!(r.err.is_empty(), "{:?}", r.err);
    assert!(
        r.out.iter().any(|l| l.contains("no context returned")),
        "{:?}",
        r.out
    );
}

#[test]
fn context_shapes_are_read_for_every_command_harness() {
    assert_eq!(context_bytes(Shape::Plain, "hello\n", "p"), Some(5));
    assert_eq!(context_bytes(Shape::None, "{\"continue\":true}", "p"), None);
    assert_eq!(
        context_bytes(
            Shape::Modified,
            r#"{"modifiedTransformedPrompt":"ctx\n\nask"}"#,
            "ask"
        ),
        Some(3 + 2)
    );
    assert_eq!(context_bytes(Shape::Additional, "", "p"), Some(0));
}

#[test]
fn a_plugin_harness_is_static_only_and_never_sends_an_event() {
    let fs = files(&[
        (
            "/home/op/.config/opencode/plugins/aclp.js",
            format!(
                "// Managed by aclp\nimport {{ opencodePlugin }} from \"file://{RUNTIME}/runtime.js\";\nexport default opencodePlugin();\n"
            ),
        ),
        ("/home/op/.config/aclp/servers.json", registry()),
        (&format!("{RUNTIME}/runtime.js"), String::new()),
    ]);
    let (p, calls, staged) = probe(&["opencode"], fs, None, |_| spawned(0, "", ""), false);

    let r = run(&p);

    assert!(r.err.is_empty(), "{:?}", r.err);
    assert!(
        r.out.iter().any(|l| l.contains("opencode): static only")),
        "{:?}",
        r.out
    );
    let calls = calls.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("node -e") && calls[0].0.contains("file:///home/op"));
    assert!(staged.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
}

#[test]
fn a_runtime_that_does_not_load_fails_a_plugin_harness() {
    let fs = files(&[
        (
            "/home/op/.omp/agent/extensions/aclp.ts",
            format!("import {{ piExtension }} from \"file://{RUNTIME}/runtime.js\";\n"),
        ),
        ("/home/op/.config/aclp/servers.json", registry()),
        (&format!("{RUNTIME}/runtime.js"), String::new()),
    ]);
    let (p, ..) = probe(
        &["omp"],
        fs,
        None,
        |_| spawned(1, "", "SyntaxError: x\n"),
        false,
    );

    let r = run(&p);

    assert!(
        r.err
            .iter()
            .any(|l| l.contains("omp") && l.contains("SyntaxError")),
        "{:?}",
        r.err
    );
}

#[test]
fn a_missing_plugin_file_or_runtime_fails() {
    let fs = files(&[("/home/op/.config/aclp/servers.json", registry())]);
    let (p, ..) = probe(&["amp"], fs, None, |_| spawned(0, "", ""), false);
    assert!(
        run(&p)
            .err
            .iter()
            .any(|l| l.contains("amp") && l.contains("missing"))
    );

    let fs = files(&[
        (
            "/home/op/.config/amp/plugins/aclp.ts",
            format!("import x from \"file://{RUNTIME}/runtime.js\";"),
        ),
        ("/home/op/.config/aclp/servers.json", registry()),
    ]);
    let (p, ..) = probe(&["amp"], fs, None, |_| spawned(0, "", ""), false);
    assert!(
        run(&p)
            .err
            .iter()
            .any(|l| l.contains("imports") && l.contains("missing"))
    );
}

#[test]
fn uninstalled_harnesses_are_skipped_and_an_empty_set_says_so() {
    let (p, calls, _) = probe(&[], claude_files(), Some(OK), |_| spawned(0, "", ""), false);

    let r = run(&p);

    assert!(r.err.is_empty());
    assert!(
        r.out
            .iter()
            .any(|l| l.contains("no aclp hooks are installed"))
    );
    assert!(calls.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
}

#[test]
fn memory_not_registered_or_aclp_unavailable_is_reported_without_sending_anything() {
    let (mut p, calls, _) = probe(
        &["claude-code"],
        claude_files(),
        Some(OK),
        |_| spawned(0, "", ""),
        false,
    );
    p.aclp.servers = Ok(Vec::new());
    let r = run(&p);
    assert!(
        r.err.iter().any(|l| l.contains("not registered")),
        "{:?}",
        r.err
    );

    p.aclp.hooks = Err("no node".to_owned());
    let r = run(&p);
    assert!(r.out.iter().any(|l| l.contains("skipped: no node")));
    assert!(calls.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
}

#[test]
fn a_memory_entry_that_needs_credentials_is_not_probed() {
    let reg = r#"{"servers":[{"name":"memory","endpoint":"https://m.test/aclp","harnesses":"all","auth":{"type":"oauth"}}]}"#;
    let fs = files(&[
        (
            "/home/op/.claude/settings.json",
            grouped("claude-code", &["SessionStart"]),
        ),
        ("/home/op/.config/aclp/servers.json", reg.to_owned()),
    ]);
    let (p, calls, _) = probe(
        &["claude-code"],
        fs,
        Some(OK),
        |_| spawned(0, "", ""),
        false,
    );

    let r = run(&p);

    assert!(
        r.err.iter().any(|l| l.contains("oauth credentials")),
        "{:?}",
        r.err
    );
    assert!(calls.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
}

#[test]
fn the_command_is_found_by_its_last_two_words_even_with_quoted_paths() {
    let cmd = "'/Users/a b/node' '/Users/a b/.config/aclp/runtime/aclp-hook.js' cursor beforeSubmitPrompt";
    let cfg = format!(
        r#"{{"version":1,"hooks":{{"beforeSubmitPrompt":[{{"command":{},"timeout":5}}]}}}}"#,
        serde_json::Value::String(cmd.to_owned())
    );

    assert_eq!(
        hook_command(&cfg, "cursor", "beforeSubmitPrompt").as_deref(),
        Some(cmd)
    );
    assert_eq!(hook_command(&cfg, "cursor", "sessionStart"), None);
    assert_eq!(hook_command(&cfg, "codex", "beforeSubmitPrompt"), None);
    assert_eq!(
        words(cmd),
        [
            "/Users/a b/node",
            "/Users/a b/.config/aclp/runtime/aclp-hook.js",
            "cursor",
            "beforeSubmitPrompt"
        ]
    );
}

#[test]
fn kiro_and_copilot_hook_layouts_are_found() {
    let kiro = format!(
        r#"{{"version":"v1","hooks":[{{"name":"aclp SessionStart","trigger":"SessionStart","action":{{"type":"command","command":{}}},"timeout":5}}]}}"#,
        serde_json::Value::String(line("kiro-cli", "SessionStart"))
    );
    let copilot = format!(
        r#"{{"version":1,"hooks":{{"sessionStart":[{{"type":"command","command":{},"timeoutSec":5}}]}}}}"#,
        serde_json::Value::String(line("copilot-cli", "sessionStart"))
    );

    assert!(hook_command(&kiro, "kiro-cli", "SessionStart").is_some());
    assert!(hook_command(&copilot, "copilot-cli", "sessionStart").is_some());
}

#[test]
fn real_spawn_pipes_stdin_sets_env_and_enforces_the_timeout() {
    let s = real_spawn(&Spawn {
        cmd: "cat; printf %s \"$ACLP_CONFIG_DIR\" >&2".to_owned(),
        stdin: "hi".to_owned(),
        env: vec![("ACLP_CONFIG_DIR".to_owned(), "/x".to_owned())],
        cwd: "/".to_owned(),
        timeout_ms: 5_000,
    });
    assert_eq!(
        (s.code, s.stdout.as_str(), s.stderr.as_str()),
        (Some(0), "hi", "/x")
    );

    let s = real_spawn(&Spawn {
        cmd: "sleep 5".to_owned(),
        stdin: String::new(),
        env: Vec::new(),
        cwd: "/".to_owned(),
        timeout_ms: 100,
    });
    assert!(s.timed_out && s.code.is_none());
}

#[test]
fn the_real_scratch_holds_only_the_registry_and_is_removed_on_drop() {
    let sc = real_scratch(r#"{"servers":[]}"#).unwrap_or_else(|e| panic!("{e}"));
    let dir = sc.dir.clone();

    assert_eq!(
        std::fs::read_to_string(format!("{dir}/servers.json")).unwrap_or_default(),
        r#"{"servers":[]}"#
    );
    assert!((sc.health)().is_none());
    std::fs::write(format!("{dir}/health.json"), OK).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((sc.health)().as_deref(), Some(OK));

    drop(sc);

    assert!(!std::path::Path::new(&dir).exists());
}
