//! The Codex CLI transport: `codex exec` spawned per call.
//!
//! Ported from `apps/server/src/llm-codex.ts`.
//!
//! Arbitrary conversational content becomes this subprocess's prompt, and the
//! host holds the data directory, the embedding key and every bearer token.
//! The containment vector is therefore load-bearing, not incidental: read-only
//! sandbox, ephemeral session, host config and rules ignored, an ephemeral
//! working directory, and every tool that could reach the network, the
//! filesystem or another agent explicitly disabled.
//!
//! No call site may add or relax a flag. [`build_codex_args`] is the only
//! builder and the recorded fixture asserts the vector, so a later trim of
//! this module fails the lane rather than silently widening the sandbox.

use std::collections::BTreeMap;

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;

use super::{
    ChatMessage, CompletionResult, CompletionUsage, LlmError, Transport, TransportFuture,
    TransportRequest,
};

pub const REQUIRED_CONTAINMENT: [&str; 6] = [
    "--ephemeral",
    "--ignore-user-config",
    "--ignore-rules",
    "--sandbox",
    "read-only",
    "--skip-git-repo-check",
];

pub const DISABLED_TOOLS: [&str; 19] = [
    "hooks",
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "remote_plugin",
    "multi_agent",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "computer_use",
    "image_generation",
    "in_app_browser",
    "goals",
    "memories",
    "chronicle",
    "tool_suggest",
    "workspace_dependencies",
    "shell_snapshot",
];

/// `buildCodexArgs`, the only builder of the argv.
#[must_use]
pub fn build_codex_args(
    model: &str,
    workspace_path: &str,
    output_path: &str,
    reasoning_effort: &str,
) -> Vec<String> {
    let mut args = vec![
        "exec".to_owned(),
        "--strict-config".to_owned(),
        "--model".to_owned(),
        model.to_owned(),
        "--config".to_owned(),
        format!("model_reasoning_effort=\"{reasoning_effort}\""),
        "--config".to_owned(),
        "approval_policy=\"never\"".to_owned(),
        "--config".to_owned(),
        "web_search=\"disabled\"".to_owned(),
    ];
    for tool in DISABLED_TOOLS {
        args.push("--disable".to_owned());
        args.push(tool.to_owned());
    }
    for flag in [
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--sandbox",
        "read-only",
        "--cd",
    ] {
        args.push(flag.to_owned());
    }
    args.push(workspace_path.to_owned());
    for flag in ["--skip-git-repo-check", "--json", "--output-last-message"] {
        args.push(flag.to_owned());
    }
    args.push(output_path.to_owned());
    args.push("-".to_owned());
    args
}

/// `buildPrompt`: system messages first, then the rest as `ROLE: content`,
/// joined with blank lines.
#[must_use]
pub fn build_prompt(messages: &[ChatMessage]) -> String {
    let mut parts: Vec<String> = messages
        .iter()
        .filter(|message| message.role == super::ChatRole::System)
        .map(|message| message.content.clone())
        .collect();
    parts.extend(
        messages
            .iter()
            .filter(|message| message.role != super::ChatRole::System)
            .map(|message| {
                format!(
                    "{}: {}",
                    message.role.as_str().to_uppercase(),
                    message.content
                )
            }),
    );
    parts.join("\n\n")
}

/// The last stderr line only.
#[must_use]
pub fn summarize_stderr(stderr: &str) -> String {
    stderr
        .split('\n')
        .map(js_trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Failures arrive on stdout as JSONL events, not on stderr. Reading only
/// stderr produced an empty message for every real failure, which is how a
/// wrong model name looked like a transport bug. `turn.failed` carries a terse
/// summary and arrives last, so taking the final message reports "unsupported
/// model" instead of the sentence that explains why — rank by how much the
/// message actually says.
#[must_use]
pub fn summarize_failure(stdout: &str, stderr: &str) -> String {
    let mut ranked: Vec<(i32, String)> = Vec::new();
    for line in stdout.split('\n') {
        let trimmed = js_trim(line);
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(event) = JsonValue::from_json_str(trimmed) else {
            continue;
        };
        if event.get("type").and_then(JsonValue::as_str) == Some("error")
            && let Some(JsonValue::String(message)) = event.get("message")
        {
            ranked.push((2, unwrap_message(message)));
        }
        if let Some(item) = event.get("item")
            && item.get("type").and_then(JsonValue::as_str) == Some("error")
            && let Some(JsonValue::String(message)) = item.get("message")
        {
            ranked.push((1, unwrap_message(message)));
        }
        if let Some(JsonValue::String(message)) = event.get("error").and_then(|e| e.get("message"))
        {
            ranked.push((0, unwrap_message(message)));
        }
    }
    ranked.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| right.1.chars().count().cmp(&left.1.chars().count()))
    });
    if let Some((_, text)) = ranked.first() {
        return text.clone();
    }
    let from_stderr = summarize_stderr(stderr);
    if from_stderr.is_empty() {
        "no error detail reported".to_owned()
    } else {
        from_stderr
    }
}

/// Codex nests the upstream API error as a JSON string inside its own message.
fn unwrap_message(raw: &str) -> String {
    let trimmed = js_trim(raw);
    if !trimmed.starts_with('{') {
        return trimmed.to_owned();
    }
    let Ok(inner) = JsonValue::from_json_str(trimmed) else {
        return trimmed.to_owned();
    };
    if let Some(JsonValue::String(message)) = inner.get("error").and_then(|e| e.get("message")) {
        return message.clone();
    }
    if let Some(JsonValue::String(message)) = inner.get("message") {
        return message.clone();
    }
    trimmed.to_owned()
}

/// A turn fails on a top-level `error` or `turn.failed` event. An `item` of
/// type `error` is a warning Codex attaches to a turn it still completes, such
/// as "skill descriptions were shortened"; reading it as failure dropped every
/// extraction while the turn's answer sat in the output file.
#[must_use]
pub fn turn_failed(stdout: &str) -> bool {
    let mut completed = false;
    let mut failed = false;
    for line in stdout.split('\n') {
        let trimmed = js_trim(line);
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(event) = JsonValue::from_json_str(trimmed) else {
            continue;
        };
        match event.get("type").and_then(JsonValue::as_str) {
            Some("turn.failed") => return true,
            Some("error") => failed = true,
            Some("turn.completed") => completed = true,
            _ => {}
        }
    }
    failed && !completed
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexUsage {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cached_input_tokens: Option<f64>,
}

/// Token counts from the JSONL event stream; absent counts are not fabricated,
/// and the last event that names a field wins.
#[must_use]
pub fn parse_usage(stdout: &str) -> CodexUsage {
    let mut usage = CodexUsage::default();
    for line in stdout.split('\n') {
        let trimmed = js_trim(line);
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(event) = JsonValue::from_json_str(trimmed) else {
            continue;
        };
        let Some(usage_value) = event.get("usage") else {
            continue;
        };
        let number = |key: &str| -> Option<f64> {
            match usage_value.get(key) {
                Some(JsonValue::Number(value)) if value.is_finite() => Some(*value),
                _ => None,
            }
        };
        if let Some(value) = number("cached_input_tokens") {
            usage.cached_input_tokens = Some(value);
        }
        if let Some(value) = number("input_tokens") {
            usage.input_tokens = Some(value);
        }
        if let Some(value) = number("output_tokens") {
            usage.output_tokens = Some(value);
        }
    }
    usage
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnResult {
    /// `None` when the process was killed by a signal, like Node's `code`.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// The spawn seam: the default runs a real subprocess; tests and `probe_login`
/// recordings drive a scripted one.
pub trait Spawner: Send + Sync {
    fn spawn<'a>(
        &'a self,
        executable: &'a str,
        args: &'a [String],
        input: &'a str,
        env: &'a BTreeMap<String, String>,
        timeout_ms: u64,
        signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> TransportFuture<'a, Result<SpawnResult, LlmError>>;
}

/// The default spawner: pipes, a deadline that kills, and a cancellation
/// signal that kills.
pub struct ProcessSpawner;

impl Spawner for ProcessSpawner {
    fn spawn<'a>(
        &'a self,
        executable: &'a str,
        args: &'a [String],
        input: &'a str,
        env: &'a BTreeMap<String, String>,
        timeout_ms: u64,
        signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> TransportFuture<'a, Result<SpawnResult, LlmError>> {
        Box::pin(async move {
            let call = super::cli::CliCall {
                executable,
                args,
                input,
                env,
                cwd: None,
                timeout_ms,
                signal,
            };
            super::cli::run_process("codex exec", false, &call).await
        })
    }
}

pub struct CodexTransportOptions {
    pub data_dir: Option<std::path::PathBuf>,
    pub executable: String,
    pub codex_home: String,
    pub reasoning_effort: Option<String>,
    pub spawner: std::sync::Arc<dyn Spawner>,
}

/// `createCodexTransport`.
pub struct CodexTransport {
    data_dir: Option<std::path::PathBuf>,
    executable: String,
    codex_home: String,
    reasoning_effort: String,
    spawner: std::sync::Arc<dyn Spawner>,
    pub meter: Option<std::sync::Arc<dyn CodexMeter>>,
}

/// The ledger seam for Codex usage: `meterCodex`'s `report`.
pub trait CodexMeter: Send + Sync {
    fn report(&self, model: &str, usage: &CodexUsage);
}

impl CodexTransport {
    #[must_use]
    pub fn new(options: CodexTransportOptions) -> Self {
        Self {
            data_dir: options.data_dir,
            executable: options.executable,
            codex_home: options.codex_home,
            reasoning_effort: options
                .reasoning_effort
                .unwrap_or_else(|| "medium".to_owned()),
            spawner: options.spawner,
            meter: None,
        }
    }

    /// The data directory the cost meter writes under, when metering is on.
    #[must_use]
    pub fn data_dir(&self) -> Option<&std::path::Path> {
        self.data_dir.as_deref()
    }

    async fn complete_inner(
        &self,
        request: TransportRequest,
    ) -> Result<CompletionResult, LlmError> {
        let workspace =
            std::env::temp_dir().join(format!("memory-codex-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&workspace)
            .await
            .map_err(|error| {
                LlmError::message(format!("could not create the codex workspace: {error}"))
            })?;
        let output_path = workspace.join("last-message.txt");
        let result = self.run(&request, &workspace, &output_path).await;
        let _ = tokio::fs::remove_dir_all(&workspace).await;
        result
    }

    async fn run(
        &self,
        request: &TransportRequest,
        workspace: &std::path::Path,
        output_path: &std::path::Path,
    ) -> Result<CompletionResult, LlmError> {
        let args = build_codex_args(
            &request.model,
            &workspace.to_string_lossy(),
            &output_path.to_string_lossy(),
            &self.reasoning_effort,
        );
        let mut env = BTreeMap::new();
        env.insert("CODEX_HOME".to_owned(), self.codex_home.clone());
        let result = self
            .spawner
            .spawn(
                &self.executable,
                &args,
                &build_prompt(&request.messages),
                &env,
                request.timeout_ms,
                request.signal.clone(),
            )
            .await?;
        let parsed = parse_usage(&result.stdout);
        if let Some(meter) = &self.meter {
            meter.report(&request.model, &parsed);
        }
        if result.code != Some(0) || turn_failed(&result.stdout) {
            return Err(LlmError::message(format!(
                "codex exec failed (exit {}): {}",
                render_exit(result.code),
                summarize_failure(&result.stdout, &result.stderr)
            )));
        }
        let content = match tokio::fs::read_to_string(output_path).await {
            Ok(text) => js_trim(&text).to_owned(),
            Err(_) => js_trim(&result.stdout).to_owned(),
        };
        if content.is_empty() {
            return Err(LlmError::message("codex exec produced no output"));
        }
        Ok(CompletionResult {
            content,
            usage: Some(CompletionUsage {
                input_tokens: parsed.input_tokens,
                output_tokens: parsed.output_tokens,
            }),
        })
    }
}

/// `String(result.code)`: a signalled process renders as `null`.
fn render_exit(code: Option<i32>) -> String {
    match code {
        Some(code) => code.to_string(),
        None => "null".to_owned(),
    }
}

impl Transport for CodexTransport {
    fn session<'a>(
        &'a self,
        request: super::SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn crate::agent::Session>, LlmError>> {
        Box::pin(async move {
            let cfg = crate::agent::backend::codex::CodexCfg {
                exe: self.executable.clone(),
                home: self.codex_home.clone(),
                model: Some(request.model),
                effort: None,
                env: super::cli::contained_env(std::env::vars()),
            };
            let session = crate::agent::backend::codex::connect(request.spec, &cfg).await?;

            Ok(Box::new(session) as Box<dyn crate::agent::Session>)
        })
    }

    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move { self.complete_inner(request).await })
    }
}

/// What `codex login status` reports, and the one place the three answers are
/// decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginStatus {
    pub authenticated: bool,
    pub subscription: bool,
    pub detail: String,
}

pub struct ProbeLoginOptions {
    pub executable: String,
    pub codex_home: String,
    pub spawner: std::sync::Arc<dyn Spawner>,
}

/// `probeLogin`.
pub async fn probe_login(options: &ProbeLoginOptions) -> LoginStatus {
    let mut env = BTreeMap::new();
    env.insert("CODEX_HOME".to_owned(), options.codex_home.clone());
    let args = vec!["login".to_owned(), "status".to_owned()];
    let result = options
        .spawner
        .spawn(&options.executable, &args, "", &env, 15_000, None)
        .await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            return LoginStatus {
                authenticated: false,
                subscription: false,
                detail: error.message,
            };
        }
    };
    let text = format!("{}\n{}", result.stdout, result.stderr).to_lowercase();
    let authenticated = result.code == Some(0) && !text.contains("not logged in");
    let subscription = authenticated && !text.contains("api key");
    LoginStatus {
        authenticated,
        subscription,
        detail: if authenticated {
            if subscription {
                "authenticated with a ChatGPT subscription".to_owned()
            } else {
                "authenticated, but with an API key rather than a subscription".to_owned()
            }
        } else {
            "not logged in - run `codex login`".to_owned()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_argv_keeps_the_containment_vector() {
        let args = build_codex_args("gpt-5.5", "/tmp/ws", "/tmp/ws/out.txt", "medium");
        for required in REQUIRED_CONTAINMENT {
            assert!(args.contains(&required.to_owned()), "{required}");
        }
        assert_eq!(
            args.iter().filter(|arg| *arg == "--disable").count(),
            DISABLED_TOOLS.len()
        );
        assert_eq!(args.first().map(String::as_str), Some("exec"));
        assert_eq!(args.last().map(String::as_str), Some("-"));
        // The workspace and the output file are the two paths the argv carries.
        let cd = args.iter().position(|arg| arg == "--cd").unwrap_or(0);
        assert_eq!(args.get(cd + 1).map(String::as_str), Some("/tmp/ws"));
        let out = args
            .iter()
            .position(|arg| arg == "--output-last-message")
            .unwrap_or(0);
        assert_eq!(
            args.get(out + 1).map(String::as_str),
            Some("/tmp/ws/out.txt")
        );
    }

    #[test]
    fn the_prompt_puts_systems_first_and_names_the_roles() {
        let messages = vec![
            ChatMessage {
                role: super::super::ChatRole::User,
                content: "u".to_owned(),
            },
            ChatMessage {
                role: super::super::ChatRole::System,
                content: "s1".to_owned(),
            },
            ChatMessage {
                role: super::super::ChatRole::Assistant,
                content: "a".to_owned(),
            },
        ];
        assert_eq!(build_prompt(&messages), "s1\n\nUSER: u\n\nASSISTANT: a");
    }

    #[test]
    fn failure_summaries_rank_and_unwrap_events() {
        let stdout = "{\"type\":\"turn.started\"}\n{\"type\":\"error\",\"message\":\"{\\\"error\\\":{\\\"message\\\":\\\"unsupported model x\\\"}}\"}\n{\"type\":\"turn.failed\",\"message\":\"terse\"}\n";
        assert_eq!(
            summarize_failure(stdout, "warning: something"),
            "unsupported model x"
        );
        assert_eq!(
            summarize_failure("{\"type\":\"error\",\"message\":\"boom\"}\n", ""),
            "boom"
        );
        assert_eq!(
            summarize_failure("plain\n", "not json\nlast line answer\n"),
            "last line answer"
        );
        assert_eq!(summarize_failure("", ""), "no error detail reported");
    }

    #[test]
    fn turn_failed_ignores_item_warnings() {
        assert!(!turn_failed(
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"error\",\"message\":\"skills shortened\"}}\n{\"type\":\"turn.completed\"}\n"
        ));
        assert!(turn_failed(
            "{\"type\":\"turn.failed\",\"message\":\"x\"}\n"
        ));
        assert!(turn_failed("{\"type\":\"error\",\"message\":\"x\"}\n"));
        assert!(!turn_failed(
            "{\"type\":\"error\",\"message\":\"x\"}\n{\"type\":\"turn.completed\"}\n"
        ));
    }

    #[test]
    fn usage_takes_the_last_number_and_never_fabricates() {
        let stdout = "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1}}\n{\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"cached_input_tokens\":4}}\n";
        let usage = parse_usage(stdout);
        assert_eq!(usage.input_tokens, Some(2.0));
        assert_eq!(usage.output_tokens, Some(3.0));
        assert_eq!(usage.cached_input_tokens, Some(4.0));
        assert_eq!(parse_usage("").input_tokens, None);
    }
}
