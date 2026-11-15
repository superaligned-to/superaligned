//! The OpenCode transport: `opencode run --standalone` spawned per call.
//!
//! OpenCode loads plugins, MCP servers, agents and skills from its config
//! directory, so a call never sees the operator's: `XDG_CONFIG_HOME` points at
//! a throwaway directory holding a generated `opencode.json` with only the
//! operator's provider definitions and a deny-all permission rule, which
//! leaves the model with no tools at all. Credentials stay where `opencode
//! auth` keeps them. The session the run creates is deleted afterwards, and
//! `--standalone` keeps the call off the operator's background service.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bfm_core::js_json::JsonValue;
use bfm_core::js_text::js_trim;

use super::cli::{CliCall, CliRunner, Readiness, discover, probe_flags, workspace};
use super::codex::{LoginStatus, build_prompt, summarize_stderr};
use super::{
    CompletionResult, CompletionUsage, LlmError, Transport, TransportFuture, TransportRequest,
};

pub const REQUIRED_FLAGS: [&str; 4] = ["--standalone", "--format", "--model", "--title"];
pub const TITLE: &str = "memory";
pub const KEY: &str = "opencode_executable";
pub const CONFIG_SCHEMA: &str = "https://opencode.ai/config.json";

const SIDE_CALL_TIMEOUT_MS: u64 = 15_000;

#[must_use]
pub fn build_opencode_args(model: &str) -> Vec<String> {
    [
        "run",
        "--standalone",
        "--format",
        "json",
        "--title",
        TITLE,
        "--model",
        model,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

#[must_use]
pub fn delete_args(session: &str) -> Vec<String> {
    ["session", "delete", "--standalone", session]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

#[must_use]
pub fn list_args() -> Vec<String> {
    ["session", "list", "--standalone"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// `opencode session list` prints `id<TAB>title<TAB>date` per session.
#[must_use]
pub fn read_session_list(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|l| l.split('\t').next())
        .map(js_trim)
        .filter(|id| id.starts_with("ses_"))
        .map(str::to_owned)
        .collect()
}

/// The generated config: the operator's `providers` (custom gateways live
/// there) and nothing else they configured, plus a rule denying every action.
#[must_use]
pub fn contained_config(user: Option<&str>) -> JsonValue {
    let mut out = vec![(
        "$schema".to_owned(),
        JsonValue::String(CONFIG_SCHEMA.to_owned()),
    )];
    if let Some(p) = user
        .and_then(|t| JsonValue::from_json_str(t).ok())
        .and_then(|v| v.get("providers").cloned())
    {
        out.push(("providers".to_owned(), p));
    }
    out.push((
        "permissions".to_owned(),
        JsonValue::Array(vec![JsonValue::Object(vec![
            ("action".to_owned(), JsonValue::String("*".to_owned())),
            ("effect".to_owned(), JsonValue::String("deny".to_owned())),
            ("resource".to_owned(), JsonValue::String("*".to_owned())),
        ])]),
    ));
    JsonValue::Object(out)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Events {
    pub session: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub usage: Option<CompletionUsage>,
}

fn tokens(part: &JsonValue, key: &str) -> f64 {
    match part.get("tokens").and_then(|t| t.get(key)) {
        Some(JsonValue::Number(n)) if n.is_finite() => *n,
        _ => 0.0,
    }
}

/// The `--format json` event stream: text parts concatenated in order, the
/// first error kept, token counts summed over finished steps.
#[must_use]
pub fn read_events(stdout: &str) -> Events {
    let mut ev = Events::default();
    for line in stdout.lines() {
        let line = js_trim(line);
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = JsonValue::from_json_str(line) else {
            continue;
        };
        if ev.session.is_none() {
            ev.session = v
                .get("sessionID")
                .and_then(JsonValue::as_str)
                .map(str::to_owned);
        }
        let part = v.get("part");
        match v.get("type").and_then(JsonValue::as_str) {
            Some("text") => {
                if let Some(t) = part.and_then(|p| p.get("text")).and_then(JsonValue::as_str) {
                    ev.text.push_str(t);
                }
            }
            Some("error") if ev.error.is_none() => {
                let e = v.get("error");
                ev.error = Some(
                    e.and_then(|e| e.get("message"))
                        .and_then(JsonValue::as_str)
                        .or_else(|| e.and_then(|e| e.get("type")).and_then(JsonValue::as_str))
                        .unwrap_or("opencode reported an error")
                        .to_owned(),
                );
            }
            Some("step_finish") => {
                if let Some(p) = part {
                    let u = ev.usage.get_or_insert(CompletionUsage {
                        input_tokens: Some(0.0),
                        output_tokens: Some(0.0),
                    });
                    u.input_tokens = Some(u.input_tokens.unwrap_or(0.0) + tokens(p, "input"));
                    u.output_tokens = Some(u.output_tokens.unwrap_or(0.0) + tokens(p, "output"));
                }
            }
            _ => {}
        }
    }
    ev
}

/// The allowlisted environment with the config directory swapped for the
/// generated one and project config and self-update switched off.
#[must_use]
pub fn call_env(base: &BTreeMap<String, String>, config_home: &Path) -> BTreeMap<String, String> {
    let mut env = base.clone();
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_home.to_string_lossy().into_owned(),
    );
    env.insert("OPENCODE_DISABLE_PROJECT_CONFIG".to_owned(), "1".to_owned());
    env.insert("OPENCODE_DISABLE_AUTOUPDATE".to_owned(), "1".to_owned());
    env
}

struct Contained {
    root: std::path::PathBuf,
    env: BTreeMap<String, String>,
    work: std::path::PathBuf,
}

async fn contain(home: &str, base: &BTreeMap<String, String>) -> Result<Contained, LlmError> {
    let root = workspace("opencode").await?;
    let config_home = root.join("config");
    let work = root.join("work");
    let made = async {
        tokio::fs::create_dir_all(config_home.join("opencode")).await?;
        tokio::fs::create_dir_all(&work).await?;
        let user = tokio::fs::read_to_string(Path::new(home).join("opencode.json"))
            .await
            .ok();
        let cfg = contained_config(user.as_deref());
        tokio::fs::write(
            config_home.join("opencode").join("opencode.json"),
            cfg.to_json_string(),
        )
        .await
    }
    .await;
    if let Err(e) = made {
        let _ = tokio::fs::remove_dir_all(&root).await;
        return Err(LlmError::message(format!(
            "could not prepare the opencode config: {e}"
        )));
    }
    let env = call_env(base, &config_home);
    Ok(Contained { root, env, work })
}

pub struct OpenCodeTransportOptions {
    pub executable: String,
    pub home: String,
    pub env: BTreeMap<String, String>,
    pub runner: Arc<dyn CliRunner>,
}

pub struct OpenCodeTransport {
    opts: OpenCodeTransportOptions,
}

impl OpenCodeTransport {
    #[must_use]
    pub fn new(opts: OpenCodeTransportOptions) -> Self {
        Self { opts }
    }

    async fn run(&self, req: TransportRequest) -> Result<CompletionResult, LlmError> {
        let exe = discover(&self.opts.executable, KEY).await?;
        let c = contain(&self.opts.home, &self.opts.env).await?;
        let args = build_opencode_args(&req.model);
        let res = self
            .opts
            .runner
            .run(CliCall {
                executable: &exe,
                args: &args,
                input: &build_prompt(&req.messages),
                env: &c.env,
                cwd: Some(&c.work),
                timeout_ms: req.timeout_ms,
                signal: req.signal.clone(),
            })
            .await;
        let ev = res.as_ref().map(|r| read_events(&r.stdout)).ok();
        let known = ev.as_ref().and_then(|e| e.session.clone());
        self.forget(&exe, &c, known).await;
        let _ = tokio::fs::remove_dir_all(&c.root).await;
        let res = res?;
        let ev = ev.unwrap_or_default();
        let exit = res.code.map_or("null".to_owned(), |c| c.to_string());
        if let Some(e) = ev.error {
            return Err(LlmError::message(format!(
                "opencode run failed (exit {exit}): {e}"
            )));
        }
        if res.code != Some(0) {
            let why = summarize_stderr(&res.stderr);
            return Err(LlmError::message(format!(
                "opencode run failed (exit {exit}): {}",
                if why.is_empty() {
                    "no error detail reported"
                } else {
                    &why
                }
            )));
        }
        let content = js_trim(&ev.text).to_owned();
        if content.is_empty() {
            return Err(LlmError::message("opencode run produced no output"));
        }
        Ok(CompletionResult {
            content,
            usage: ev.usage,
        })
    }
}

impl OpenCodeTransport {
    /// Deletes the call's session. A run killed at its deadline printed no
    /// session id, so the sessions of its private working directory are
    /// listed and deleted instead.
    async fn forget(&self, exe: &str, c: &Contained, known: Option<String>) {
        let side = |args: Vec<String>| async move {
            self.opts
                .runner
                .run(CliCall {
                    executable: exe,
                    args: &args,
                    input: "",
                    env: &c.env,
                    cwd: Some(&c.work),
                    timeout_ms: SIDE_CALL_TIMEOUT_MS,
                    signal: None,
                })
                .await
        };
        let ids = match known {
            Some(id) => vec![id],
            None => match side(list_args()).await {
                Ok(r) => read_session_list(&r.stdout),
                Err(_) => Vec::new(),
            },
        };
        for id in ids {
            let _ = side(delete_args(&id)).await;
        }
    }
}

impl Transport for OpenCodeTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(self.run(request))
    }
}

/// `opencode auth list` prints one stored credential per line.
#[must_use]
pub fn read_login(code: Option<i32>, stdout: &str) -> LoginStatus {
    let n = stdout.lines().filter(|l| !js_trim(l).is_empty()).count();
    let authenticated = code == Some(0) && n > 0;
    LoginStatus {
        authenticated,
        subscription: authenticated,
        detail: if authenticated {
            format!("{n} stored credential(s)")
        } else {
            "no stored credentials - run `opencode auth login`".to_owned()
        },
    }
}

pub async fn readiness(
    runner: &dyn CliRunner,
    executable: &str,
    home: &str,
    base: &BTreeMap<String, String>,
) -> Result<Readiness, LlmError> {
    let exe = discover(executable, KEY).await?;
    let c = contain(home, base).await?;
    let probed = async {
        let version =
            probe_flags(runner, &exe, &c.env, &["run", "--help"], &REQUIRED_FLAGS).await?;
        let args = vec!["auth".to_owned(), "list".to_owned()];
        let res = runner
            .run(CliCall {
                executable: &exe,
                args: &args,
                input: "",
                env: &c.env,
                cwd: Some(&c.work),
                timeout_ms: SIDE_CALL_TIMEOUT_MS,
                signal: None,
            })
            .await?;
        Ok::<_, LlmError>((version, read_login(res.code, &res.stdout)))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&c.root).await;
    let (version, login) = probed?;
    Ok(Readiness {
        executable: exe,
        version,
        login,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = include_str!("fixtures/opencode-result.jsonl");
    const STEPS: &str = include_str!("fixtures/opencode-steps.jsonl");
    const ERROR: &str = include_str!("fixtures/opencode-error.jsonl");

    #[test]
    fn the_argv_runs_standalone_with_a_fixed_title() {
        let args = build_opencode_args("opencode-go/glm-5");
        assert_eq!(
            args,
            [
                "run",
                "--standalone",
                "--format",
                "json",
                "--title",
                "memory",
                "--model",
                "opencode-go/glm-5"
            ]
        );
        for flag in REQUIRED_FLAGS {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        assert!(!args.iter().any(|a| a == "--auto"));
        assert_eq!(
            delete_args("ses_1"),
            ["session", "delete", "--standalone", "ses_1"]
        );
    }

    #[test]
    fn the_config_keeps_only_providers_and_denies_everything() {
        let user = r#"{"model":"x/y","mcp":{"servers":{"a":{}}},"plugins":["p"],"permissions":[{"action":"*","effect":"allow","resource":"*"}],"providers":{"gw":{"settings":{"baseURL":"https://gw"}}}}"#;
        let c = contained_config(Some(user));
        assert_eq!(
            c.to_json_string(),
            r#"{"$schema":"https://opencode.ai/config.json","providers":{"gw":{"settings":{"baseURL":"https://gw"}}},"permissions":[{"action":"*","effect":"deny","resource":"*"}]}"#
        );
        let bare = contained_config(Some("// jsonc is skipped\n{}"));
        assert!(bare.get("providers").is_none());
        assert!(contained_config(None).get("permissions").is_some());
    }

    #[test]
    fn the_recorded_streams_are_read() {
        let ok = read_events(RESULT);
        assert_eq!(ok.text, "{\"answer\":\"pong\"}");
        assert_eq!(
            ok.session.as_deref(),
            Some("ses_ea0bc6ab2ffeVU7dzQiSOKoFKL")
        );
        assert_eq!(ok.error, None);
        let steps = read_events(STEPS);
        assert!(steps.text.starts_with("I can't do that in this session"));
        let u = steps.usage.unwrap_or_default();
        assert_eq!(
            (u.input_tokens, u.output_tokens),
            (Some(408.0), Some(102.0))
        );
        let err = read_events(ERROR);
        assert_eq!(
            err.error.as_deref(),
            Some("Model unavailable: opencode-go/nope")
        );
        assert!(err.session.is_some());
    }

    #[test]
    fn the_session_list_yields_ids() {
        assert_eq!(
            read_session_list("ses_a\tmemory\t10/21/2026, 6:20:57 PM\nnoise\nses_b\tx\n"),
            ["ses_a", "ses_b"]
        );
        assert!(read_session_list("").is_empty());
    }

    #[test]
    fn the_login_counts_stored_credentials() {
        assert!(read_login(Some(0), "OpenCode Go   API key   stored\n").authenticated);
        assert!(!read_login(Some(0), "\n").authenticated);
        assert!(!read_login(Some(1), "x\n").authenticated);
    }

    #[cfg(unix)]
    mod with_a_fake_binary {
        use super::super::super::cli::ContainedRunner;
        use super::super::super::cli::fake::{base_env, fake_cli, recorded};
        use super::*;

        fn transport(exe: &str, home: &str) -> OpenCodeTransport {
            OpenCodeTransport::new(OpenCodeTransportOptions {
                executable: exe.to_owned(),
                home: home.to_owned(),
                env: base_env(),
                runner: Arc::new(ContainedRunner),
            })
        }

        fn request(timeout_ms: u64) -> TransportRequest {
            TransportRequest {
                model: "opencode-go/glm-5".to_owned(),
                job: None,
                messages: vec![
                    super::super::super::system_message("extract facts"),
                    super::super::super::user_message("the sky is blue"),
                ],
                timeout_ms,
                signal: None,
            }
        }

        fn fixture(text: &str) -> std::path::PathBuf {
            let p = std::env::temp_dir().join(format!(
                "memory-opencode-fixture-{}.jsonl",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::write(&p, text).unwrap_or_else(|e| panic!("{e}"));
            p
        }

        fn script(stream: &std::path::Path, exit: i32) -> String {
            format!(
                "if [ \"$1\" = session ]; then printf '%s\\n' \"$@\" >> \"$(dirname \"$0\")/deleted\"; exit 0; fi\ncp \"$XDG_CONFIG_HOME/opencode/opencode.json\" \"$(dirname \"$0\")/config\"\ncat '{}'\nexit {exit}",
                stream.display()
            )
        }

        #[tokio::test]
        async fn a_call_runs_contained_and_deletes_its_session() {
            let home = fake_cli("home", "exit 0");
            std::fs::write(
                home.dir.join("opencode.json"),
                r#"{"plugins":["p"],"providers":{"gw":{}}}"#,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            let stream = fixture(RESULT);
            let cli = fake_cli("opencode", &script(&stream, 0));
            let r = transport(&cli.exe, &home.dir.to_string_lossy())
                .complete(request(10_000))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let _ = std::fs::remove_file(&stream);
            assert_eq!(r.content, "{\"answer\":\"pong\"}");
            assert_eq!(
                recorded(&cli.dir, "stdin"),
                "extract facts\n\nUSER: the sky is blue"
            );
            assert_eq!(
                recorded(&cli.dir, "config"),
                r#"{"$schema":"https://opencode.ai/config.json","providers":{"gw":{}},"permissions":[{"action":"*","effect":"deny","resource":"*"}]}"#
            );
            assert_eq!(
                recorded(&cli.dir, "deleted"),
                "session\ndelete\n--standalone\nses_ea0bc6ab2ffeVU7dzQiSOKoFKL\n"
            );
            let env = recorded(&cli.dir, "env");
            assert!(!env.contains("secret"), "{env}");
            assert!(env.contains("OPENCODE_DISABLE_PROJECT_CONFIG=1"), "{env}");
            assert!(
                env.contains("XDG_CONFIG_HOME=") && env.contains("memory-opencode-"),
                "{env}"
            );
            let cwd = recorded(&cli.dir, "cwd");
            assert!(cwd.contains("memory-opencode-"), "{cwd}");
            assert!(
                !Path::new(js_trim(&cwd)).exists(),
                "the workspace is removed"
            );
        }

        #[tokio::test]
        async fn an_error_event_fails_the_call_and_still_deletes_the_session() {
            let stream = fixture(ERROR);
            let cli = fake_cli("opencode", &script(&stream, 1));
            let e = transport(&cli.exe, "/nonexistent")
                .complete(request(10_000))
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            let _ = std::fs::remove_file(&stream);
            assert_eq!(
                e.message,
                "opencode run failed (exit 1): Model unavailable: opencode-go/nope"
            );
            assert!(recorded(&cli.dir, "deleted").contains("ses_ea0bc11efffeg5W0CjxluHp7ak"));
        }

        #[tokio::test]
        async fn a_hung_call_is_killed_and_its_listed_session_deleted() {
            let cli = fake_cli(
                "opencode",
                "case \"$1\" in\nrun) sleep 30;;\nsession) if [ \"$2\" = list ]; then printf 'ses_hung\\tmemory\\t10/21/2026\\n'; else printf '%s\\n' \"$@\" >> \"$(dirname \"$0\")/deleted\"; fi;;\nesac",
            );
            let e = transport(&cli.exe, "/nonexistent")
                .complete(request(300))
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            assert_eq!(e.message, "opencode run exceeded 300ms");
            assert_eq!(
                recorded(&cli.dir, "deleted"),
                "session\ndelete\n--standalone\nses_hung\n"
            );
        }

        #[tokio::test]
        async fn readiness_needs_the_v2_flags_and_a_credential() {
            let help = REQUIRED_FLAGS.join(" ");
            let cli = fake_cli(
                "opencode",
                &format!(
                    "case \"$1\" in --version) echo 'opencode v2.0.16';; run) echo '{help}';; auth) echo 'OpenCode Go  API key  stored';; esac"
                ),
            );
            let r = readiness(&ContainedRunner, &cli.exe, "/nonexistent", &base_env())
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(r.version, "opencode v2.0.16");
            assert!(r.ready());
            let v1 = fake_cli(
                "opencode",
                "case \"$1\" in --version) echo '0.15.0';; *) echo '--format --model --title';; esac",
            );
            let e = readiness(&ContainedRunner, &v1.exe, "/nonexistent", &base_env())
                .await
                .err()
                .unwrap_or_else(|| panic!("passed"));
            assert!(
                e.message
                    .ends_with("(0.15.0) lacks --standalone; upgrade it"),
                "{}",
                e.message
            );
        }
    }
}
