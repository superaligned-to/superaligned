//! The Claude Code transport: `claude -p` spawned per call.
//!
//! The same containment rule as the Codex transport holds here: conversation
//! text becomes the prompt, so the call runs with no tools, no MCP servers, no
//! hooks, no user or project settings or CLAUDE.md, no saved session, an
//! allowlisted environment and a throwaway working directory.
//! [`build_claude_args`] is the only builder of the argv. `--bare`
//! and `--dangerously-skip-permissions` are never passed: the first skips the
//! subscription login, the second lifts the permission gate.

use std::collections::BTreeMap;
use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;

use super::cli::{CliCall, CliRunner, Readiness, discover, probe_flags, workspace};
use super::codex::{LoginStatus, summarize_stderr};
use super::{
    ChatMessage, ChatRole, CompletionResult, CompletionUsage, LlmError, Transport, TransportFuture,
    TransportRequest,
};

pub const REQUIRED_FLAGS: [&str; 11] = [
    "--output-format",
    "--json-schema",
    "--tools",
    "--strict-mcp-config",
    "--mcp-config",
    "--settings",
    "--setting-sources",
    "--no-session-persistence",
    "--permission-mode",
    "--model",
    "--system-prompt",
];

pub const OUTPUT_SCHEMA: &str = r#"{"type":"object"}"#;
pub const NO_MCP: &str = r#"{"mcpServers":{}}"#;
pub const NO_HOOKS: &str = r#"{"disableAllHooks":true}"#;
pub const DEFAULT_SYSTEM: &str = "Answer with a single JSON object and nothing else.";
pub const KEY: &str = "claudeExecutable";

const LOGIN_TIMEOUT_MS: u64 = 15_000;

#[must_use]
pub fn build_claude_args(model: &str, system: &str) -> Vec<String> {
    [
        "-p",
        "--output-format",
        "json",
        "--json-schema",
        OUTPUT_SCHEMA,
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        NO_MCP,
        "--settings",
        NO_HOOKS,
        "--setting-sources",
        "",
        "--no-session-persistence",
        "--permission-mode",
        "dontAsk",
        "--model",
        model,
        "--system-prompt",
        system,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// The system messages become `--system-prompt` (replacing Claude Code's own
/// agent prompt); the rest is the stdin prompt as `ROLE: content`.
#[must_use]
pub fn split_messages(messages: &[ChatMessage]) -> (String, String) {
    let system: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == ChatRole::System)
        .map(|m| m.content.as_str())
        .collect();
    let prompt: Vec<String> = messages
        .iter()
        .filter(|m| m.role != ChatRole::System)
        .map(|m| format!("{}: {}", m.role.as_str().to_uppercase(), m.content))
        .collect();
    let system = if system.is_empty() {
        DEFAULT_SYSTEM.to_owned()
    } else {
        system.join("\n\n")
    };
    (system, prompt.join("\n\n"))
}

fn number(v: &JsonValue, key: &str) -> f64 {
    match v.get(key) {
        Some(JsonValue::Number(n)) if n.is_finite() => *n,
        _ => 0.0,
    }
}

fn read_usage(res: &JsonValue) -> Option<CompletionUsage> {
    let u = res.get("usage")?;
    Some(CompletionUsage {
        input_tokens: Some(
            number(u, "input_tokens")
                + number(u, "cache_creation_input_tokens")
                + number(u, "cache_read_input_tokens"),
        ),
        output_tokens: Some(number(u, "output_tokens")),
    })
}

/// The `--output-format json` result: `structured_output` when the schema
/// call produced one, the `result` text otherwise; `is_error` or a non-success
/// subtype is a failure carrying the CLI's own sentence.
pub fn read_result(stdout: &str, stderr: &str) -> Result<CompletionResult, String> {
    let res = stdout
        .lines()
        .rev()
        .map(js_trim)
        .find(|l| l.starts_with('{'))
        .and_then(|l| JsonValue::from_json_str(l).ok())
        .ok_or_else(|| {
            let s = summarize_stderr(stderr);
            if s.is_empty() {
                "no result was reported".to_owned()
            } else {
                s
            }
        })?;
    let text = res
        .get("result")
        .and_then(JsonValue::as_str)
        .map(js_trim)
        .unwrap_or("");
    let failed = matches!(res.get("is_error"), Some(JsonValue::Bool(true)))
        || res.get("subtype").and_then(JsonValue::as_str) != Some("success");
    if failed {
        let subtype = res
            .get("subtype")
            .and_then(JsonValue::as_str)
            .unwrap_or("error");
        return Err(if text.is_empty() {
            subtype.to_owned()
        } else {
            text.to_owned()
        });
    }
    let content = match res.get("structured_output") {
        Some(JsonValue::Null) | None => text.to_owned(),
        Some(v) => v.to_json_string(),
    };
    if content.is_empty() {
        return Err("claude produced no output".to_owned());
    }
    Ok(CompletionResult {
        content,
        usage: read_usage(&res),
    })
}

/// The environment a call sees: the allowlisted parent variables plus
/// `CLAUDE_CONFIG_DIR` when a home is configured. Left unset, the CLI uses
/// its default home and the login it keeps there.
#[must_use]
pub fn call_env(base: &BTreeMap<String, String>, home: Option<&str>) -> BTreeMap<String, String> {
    let mut env = base.clone();
    if let Some(h) = home {
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), h.to_owned());
    }
    env
}

pub struct ClaudeTransportOptions {
    pub executable: String,
    pub home: Option<String>,
    pub env: BTreeMap<String, String>,
    pub runner: Arc<dyn CliRunner>,
}

pub struct ClaudeTransport {
    opts: ClaudeTransportOptions,
}

impl ClaudeTransport {
    #[must_use]
    pub fn new(opts: ClaudeTransportOptions) -> Self {
        Self { opts }
    }

    async fn run(&self, req: TransportRequest) -> Result<CompletionResult, LlmError> {
        let exe = discover(&self.opts.executable, KEY).await?;
        let ws = workspace("claude").await?;
        let (system, prompt) = split_messages(&req.messages);
        let args = build_claude_args(&req.model, &system);
        let env = call_env(&self.opts.env, self.opts.home.as_deref());
        let res = self
            .opts
            .runner
            .run(CliCall {
                executable: &exe,
                args: &args,
                input: &prompt,
                env: &env,
                cwd: Some(&ws),
                timeout_ms: req.timeout_ms,
                signal: req.signal.clone(),
            })
            .await;
        let _ = tokio::fs::remove_dir_all(&ws).await;
        let res = res?;
        let parsed = read_result(&res.stdout, &res.stderr);
        match (res.code, parsed) {
            (Some(0), Ok(r)) => Ok(r),
            (code, Err(why)) => Err(LlmError::message(format!(
                "claude -p failed (exit {}): {why}",
                code.map_or("null".to_owned(), |c| c.to_string())
            ))),
            (code, Ok(_)) => Err(LlmError::message(format!(
                "claude -p failed (exit {}): {}",
                code.map_or("null".to_owned(), |c| c.to_string()),
                summarize_stderr(&res.stderr)
            ))),
        }
    }
}

impl Transport for ClaudeTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(self.run(request))
    }
}

/// `claude auth status` prints JSON whether or not a login exists.
#[must_use]
pub fn read_login(stdout: &str) -> LoginStatus {
    let Ok(v) = JsonValue::from_json_str(js_trim(stdout)) else {
        return LoginStatus {
            authenticated: false,
            subscription: false,
            detail: "could not read `claude auth status`".to_owned(),
        };
    };
    let authenticated = matches!(v.get("loggedIn"), Some(JsonValue::Bool(true)));
    let method = v
        .get("authMethod")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let plan = v.get("subscriptionType").and_then(JsonValue::as_str);
    let subscription = authenticated && method == "claude.ai";
    let detail = match (authenticated, subscription, plan) {
        (false, _, _) => "not logged in - run `claude auth login`".to_owned(),
        (true, true, Some(p)) => format!("authenticated with a Claude {p} subscription"),
        (true, true, None) => "authenticated with a Claude subscription".to_owned(),
        (true, false, _) => format!("authenticated by {method}, which bills the API"),
    };
    LoginStatus {
        authenticated,
        subscription,
        detail,
    }
}

/// What `init` offers and `doctor` re-checks: the binary is found, answers
/// `--version`, still has every flag the call needs, and is signed in.
pub async fn readiness(
    runner: &dyn CliRunner,
    executable: &str,
    home: Option<&str>,
    base: &BTreeMap<String, String>,
) -> Result<Readiness, LlmError> {
    let exe = discover(executable, KEY).await?;
    let env = call_env(base, home);
    let version = probe_flags(runner, &exe, &env, &["--help"], &REQUIRED_FLAGS).await?;
    let args = vec!["auth".to_owned(), "status".to_owned()];
    let res = runner
        .run(CliCall {
            executable: &exe,
            args: &args,
            input: "",
            env: &env,
            cwd: None,
            timeout_ms: LOGIN_TIMEOUT_MS,
            signal: None,
        })
        .await?;
    Ok(Readiness {
        executable: exe,
        version,
        login: read_login(&res.stdout),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = include_str!("fixtures/claude-result.json");
    const ERROR: &str = include_str!("fixtures/claude-error.json");
    const LOGGED_IN: &str = include_str!("fixtures/claude-auth-status.json");
    const LOGGED_OUT: &str = include_str!("fixtures/claude-auth-logged-out.json");

    #[test]
    fn the_argv_keeps_the_containment_vector() {
        let args = build_claude_args("haiku", "sys");
        let at = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .map(String::as_str)
        };
        assert_eq!(args.first().map(String::as_str), Some("-p"));
        assert_eq!(at("--output-format"), Some("json"));
        assert_eq!(at("--json-schema"), Some(OUTPUT_SCHEMA));
        assert_eq!(at("--tools"), Some(""));
        assert_eq!(at("--mcp-config"), Some(NO_MCP));
        assert_eq!(at("--settings"), Some(NO_HOOKS));
        assert_eq!(at("--setting-sources"), Some(""));
        assert_eq!(at("--permission-mode"), Some("dontAsk"));
        assert_eq!(at("--model"), Some("haiku"));
        assert_eq!(at("--system-prompt"), Some("sys"));
        for flag in REQUIRED_FLAGS {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        assert!(!args.iter().any(|a| a == "--bare"));
        assert!(!args.iter().any(|a| a.contains("dangerously")));
        assert!(!args.iter().any(|a| a == "bypassPermissions"));
    }

    #[test]
    fn system_messages_become_the_system_prompt() {
        let msgs = vec![
            super::super::user_message("u"),
            super::super::system_message("s1"),
            super::super::system_message("s2"),
        ];
        assert_eq!(
            split_messages(&msgs),
            ("s1\n\ns2".to_owned(), "USER: u".to_owned())
        );
        assert_eq!(
            split_messages(&[super::super::user_message("u")]).0,
            DEFAULT_SYSTEM
        );
    }

    #[test]
    fn the_recorded_result_yields_the_structured_output() {
        let r = read_result(RESULT, "").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.content, "{\"answer\":\"pong\"}");
        let u = r.usage.unwrap_or_default();
        assert_eq!(u.input_tokens, Some(3571.0));
        assert_eq!(u.output_tokens, Some(53.0));
    }

    #[test]
    fn the_recorded_error_carries_the_cli_sentence() {
        let e = read_result(ERROR, "").err().unwrap_or_default();
        assert!(
            e.starts_with("There's an issue with the selected model (nope-model-x)."),
            "{e}"
        );
        assert_eq!(
            read_result("", "boom\nlast line\n").err().as_deref(),
            Some("last line")
        );
        assert_eq!(
            read_result(r#"{"subtype":"error_max_turns","is_error":false}"#, "")
                .err()
                .as_deref(),
            Some("error_max_turns")
        );
        assert_eq!(
            read_result(
                r#"{"subtype":"success","result":"plain","structured_output":null}"#,
                ""
            )
            .map(|r| r.content)
            .ok()
            .as_deref(),
            Some("plain")
        );
    }

    #[test]
    fn the_recorded_logins_are_read() {
        let l = read_login(LOGGED_IN);
        assert!(l.authenticated && l.subscription);
        assert_eq!(l.detail, "authenticated with a Claude max subscription");
        let l = read_login(LOGGED_OUT);
        assert!(!l.authenticated);
        assert_eq!(l.detail, "not logged in - run `claude auth login`");
        let l = read_login(r#"{"loggedIn":true,"authMethod":"apiKey"}"#);
        assert!(l.authenticated && !l.subscription);
        assert!(!read_login("nope").authenticated);
    }

    #[cfg(unix)]
    mod with_a_fake_binary {
        use super::super::super::cli::ContainedRunner;
        use super::super::super::cli::fake::{base_env, fake_cli, recorded};
        use super::*;

        fn transport(exe: &str, home: Option<&str>) -> ClaudeTransport {
            ClaudeTransport::new(ClaudeTransportOptions {
                executable: exe.to_owned(),
                home: home.map(str::to_owned),
                env: base_env(),
                runner: Arc::new(ContainedRunner),
            })
        }

        fn request(timeout_ms: u64) -> TransportRequest {
            TransportRequest {
                model: "haiku".to_owned(),
                messages: vec![
                    super::super::super::system_message("extract facts"),
                    super::super::super::user_message("the sky is blue"),
                ],
                timeout_ms,
                signal: None,
            }
        }

        #[tokio::test]
        async fn a_call_runs_contained_and_reads_the_structured_output() {
            let fixture = std::env::temp_dir().join(format!(
                "memory-claude-result-{}.json",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::write(&fixture, RESULT).unwrap_or_else(|e| panic!("{e}"));
            let cli = fake_cli("claude", &format!("cat '{}'", fixture.display()));
            let r = transport(&cli.exe, Some("/tmp/claude-home"))
                .complete(request(10_000))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let _ = std::fs::remove_file(&fixture);
            assert_eq!(r.content, "{\"answer\":\"pong\"}");
            let argv: Vec<String> = recorded(&cli.dir, "argv")
                .lines()
                .map(str::to_owned)
                .collect();
            assert_eq!(argv, build_claude_args("haiku", "extract facts"));
            assert_eq!(recorded(&cli.dir, "stdin"), "USER: the sky is blue");
            let env = recorded(&cli.dir, "env");
            assert!(!env.contains("secret"), "{env}");
            assert!(env.contains("CLAUDE_CONFIG_DIR=/tmp/claude-home"), "{env}");
            let cwd = recorded(&cli.dir, "cwd");
            assert!(cwd.contains("memory-claude-"), "{cwd}");
            assert!(
                !std::path::Path::new(js_trim(&cwd)).exists(),
                "the workspace is removed"
            );
        }

        #[tokio::test]
        async fn a_failed_call_reports_the_exit_and_the_cli_sentence() {
            let fixture = std::env::temp_dir().join(format!(
                "memory-claude-error-{}.json",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::write(&fixture, ERROR).unwrap_or_else(|e| panic!("{e}"));
            let cli = fake_cli("claude", &format!("cat '{}'; exit 1", fixture.display()));
            let e = transport(&cli.exe, None)
                .complete(request(10_000))
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            let _ = std::fs::remove_file(&fixture);
            assert!(
                e.message.starts_with(
                    "claude -p failed (exit 1): There's an issue with the selected model"
                ),
                "{}",
                e.message
            );
            assert!(!recorded(&cli.dir, "env").contains("CLAUDE_CONFIG_DIR"));
        }

        #[tokio::test]
        async fn a_hung_call_is_killed_at_the_deadline() {
            let cli = fake_cli("claude", "sleep 30");
            let e = transport(&cli.exe, None)
                .complete(request(300))
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            assert_eq!(e.message, "claude -p exceeded 300ms");
        }

        #[tokio::test]
        async fn readiness_probes_the_flags_and_the_login() {
            let help = REQUIRED_FLAGS.join(" ");
            let status = LOGGED_IN.replace('\n', " ");
            let cli = fake_cli(
                "claude",
                &format!(
                    "case \"$1\" in --version) echo '2.1.306 (Claude Code)';; --help) echo '{help}';; auth) echo '{status}';; esac"
                ),
            );
            let r = readiness(&ContainedRunner, &cli.exe, None, &base_env())
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(r.version, "2.1.306 (Claude Code)");
            assert!(r.ready());
            let old = fake_cli(
                "claude",
                "case \"$1\" in --version) echo '1.0.0 (Claude Code)';; *) echo '--model --tools';; esac",
            );
            let e = readiness(&ContainedRunner, &old.exe, None, &base_env())
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            assert!(
                e.message.contains("lacks --output-format, --json-schema"),
                "{}",
                e.message
            );
        }
    }
}
