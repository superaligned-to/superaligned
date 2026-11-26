//! Harness CLIs as inference: `claude`, `codex`, `opencode`, `agy` and `pi`,
//! each run headless, one process per completion, with its own tools off.
//!
//! [`SPECS`] is the one table of what differs between them. Every call gets the
//! prompt on stdin, a fresh empty working directory that is removed afterwards,
//! and the parent environment without BFM's secrets. `PWD` names that directory
//! too, because OpenCode starts in `PWD` rather than where it was spawned.
//! `ACLP_CONFIG_DIR` points there as well, so BFM's own capture hooks inside
//! the harness find no server and the extraction prompt is never observed as a
//! new turn.
//!
//! Tool calls ride a JSON turn protocol. The prompt carries the tools and the
//! conversation in Chat Completions shape and asks for the next assistant
//! message as one JSON object; [`ChatSession`] maps it to the same events an
//! HTTP endpoint produces, so the tool loop still runs in BFM.
//!
//! Conversation text reaches a local agent CLI here. Nothing goes through a
//! shell and no permission-skipping or auto-approve flag is ever passed.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Semaphore, watch};

use bfm_core::json::{obj, s};
use bfm_core::scrub::scrub_text;
use bfm_service::config::SECRET_ENV;

use super::openai::{Turn, read_turn};
use super::{
    ChatMessage, ChatRole, CompletionResult, CompletionUsage, LlmError, SessionRequest, Transport,
    TransportFuture, TransportRequest, extract_json,
};
use crate::agent::backend::chat::{ChatSession, TurnRequest, TurnSource, tool_json};
use crate::agent::{Session, ToolSpec, cancelled, sum};

const OUTPUT_CAP: usize = 8 * 1024 * 1024;
const DETAIL_CHARS: usize = 600;
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
const NO_ANSWER: &str = "printed no answer";

const OPENCODE_DENY: &str = r#"{"permissions":[{"action":"*","resource":"*","effect":"deny"}]}"#;
const AGY_DENY: &str = r#"{"toolPermission":"strict","permissions":{"deny":["read_file(*)","write_file(*)","read_url(*)","execute_url(*)","command(*)","mcp(*)"]}}"#;

const TURN_SCHEMA: &str = r#"{"type":"object","properties":{"content":{"type":"string"},"tool_calls":{"type":"array","items":{"type":"object","properties":{"function":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name","arguments"]}},"required":["function"]}}}}"#;
const TOOLS: &str = "You cannot run tools yourself. These are the only tools, in OpenAI function format. The caller runs the ones you ask for and sends back their results:";
const HISTORY: &str = "The conversation so far, one OpenAI chat message per line:";
const REPLY: &str = "Reply with exactly one JSON object and nothing else: the next assistant message. To call tools: {\"tool_calls\":[{\"function\":{\"name\":\"<tool name>\",\"arguments\":{}}}]}. To finish: {\"content\":\"<final text>\"}.";

pub struct Spec {
    pub provider: &'static str,
    pub bin: &'static str,
    pub args: &'static [&'static str],
    pub model: &'static str,
    pub schema: Option<&'static str>,
    pub env: &'static [(&'static str, &'static str)],
    pub stdin: fn(&str) -> String,
    pub read: fn(&str) -> Result<CompletionResult, String>,
}

pub static SPECS: [Spec; 5] = [
    Spec {
        provider: "claude-code",
        bin: "claude",
        args: &[
            "-p",
            "--output-format",
            "json",
            "--safe-mode",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-session-persistence",
        ],
        model: "--model",
        schema: Some("--json-schema"),
        env: &[],
        stdin: plain,
        read: read_claude,
    },
    Spec {
        provider: "codex",
        bin: "codex",
        args: &[
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--disable",
            "shell_tool",
            "--disable",
            "unified_exec",
            "--disable",
            "apps",
            "--disable",
            "plugins",
            "--disable",
            "multi_agent",
            "--disable",
            "hooks",
            "--config",
            "web_search=\"disabled\"",
        ],
        model: "--model",
        schema: None,
        env: &[],
        stdin: plain,
        read: read_codex,
    },
    Spec {
        provider: "opencode",
        bin: "opencode",
        args: &["run", "--standalone", "--format", "json", "--archived"],
        model: "--model",
        schema: None,
        env: &[("OPENCODE_CONFIG_CONTENT", OPENCODE_DENY)],
        stdin: plain,
        read: read_opencode,
    },
    Spec {
        provider: "agy",
        bin: "agy",
        args: &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            "--settings",
            AGY_DENY,
        ],
        model: "--model",
        schema: Some("--json-schema"),
        env: &[],
        stdin: agy_message,
        read: read_agy,
    },
    Spec {
        provider: "pi",
        bin: "pi",
        args: &[
            "--print",
            "--no-session",
            "--no-tools",
            "--no-mcp",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
        ],
        model: "--model",
        schema: None,
        env: &[],
        stdin: plain,
        read: read_pi,
    },
];

#[must_use]
pub fn spec(provider: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.provider == provider)
}

fn plain(prompt: &str) -> String {
    prompt.to_owned()
}

fn agy_message(prompt: &str) -> String {
    let msg = obj(vec![
        ("event", s("user")),
        ("message", obj(vec![("content", s(prompt))])),
    ]);

    format!("{msg}\n")
}

fn events(out: &str) -> impl Iterator<Item = Value> + '_ {
    out.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
}

fn text_at<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or_default()
}

fn usage(v: Option<&Value>, input: &[&str], output: &str) -> Option<CompletionUsage> {
    let v = v.filter(|v| v.is_object())?;
    let n = |k: &str| v.get(k).and_then(Value::as_f64);
    let read: Vec<f64> = input.iter().filter_map(|k| n(k)).collect();

    Some(CompletionUsage {
        input_tokens: (!read.is_empty()).then(|| read.iter().sum()),
        output_tokens: n(output),
    })
}

fn answer(text: &str, usage: Option<CompletionUsage>) -> Result<CompletionResult, String> {
    let content = text.trim();

    if content.is_empty() {
        return Err(NO_ANSWER.to_owned());
    }

    Ok(CompletionResult {
        content: content.to_owned(),
        usage,
    })
}

fn structured(v: &Value, text: &str) -> String {
    match v.get("structured_output") {
        Some(o) if !o.is_null() => o.to_string(),
        _ => text.to_owned(),
    }
}

fn read_claude(out: &str) -> Result<CompletionResult, String> {
    let v = serde_json::from_str::<Value>(out.trim()).map_err(|_| NO_ANSWER.to_owned())?;
    let text = text_at(&v, "/result");

    if v.get("is_error").and_then(Value::as_bool) != Some(false) {
        return Err(answer(text, None).map_or_else(|e| e, |r| r.content));
    }

    answer(
        &structured(&v, text),
        usage(
            v.get("usage"),
            &[
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
            ],
            "output_tokens",
        ),
    )
}

fn read_codex(out: &str) -> Result<CompletionResult, String> {
    let mut text = String::new();
    let mut used = None;
    let mut why = NO_ANSWER.to_owned();

    for e in events(out) {
        match text_at(&e, "/type") {
            "item.completed" if text_at(&e, "/item/type") == "agent_message" => {
                text = text_at(&e, "/item/text").to_owned();
            }
            "turn.completed" => used = usage(e.get("usage"), &["input_tokens"], "output_tokens"),
            "turn.failed" => return Err(text_at(&e, "/error/message").to_owned()),
            "error" => why = text_at(&e, "/message").to_owned(),
            _ => {}
        }
    }

    answer(&text, used).map_err(|_| why)
}

fn read_opencode(out: &str) -> Result<CompletionResult, String> {
    let mut text = String::new();
    let mut used: Option<CompletionUsage> = None;

    for e in events(out) {
        match text_at(&e, "/type") {
            "text" => text.push_str(text_at(&e, "/part/text")),
            "error" => return Err(text_at(&e, "/error/message").to_owned()),
            "step_finish" => {
                if let Some(u) = usage(e.pointer("/part/tokens"), &["input"], "output") {
                    used = Some(sum(&used.unwrap_or_default(), &u));
                }
            }
            _ => {}
        }
    }

    answer(&text, used)
}

fn read_agy(out: &str) -> Result<CompletionResult, String> {
    let res = events(out)
        .find(|e| text_at(e, "/event") == "result")
        .and_then(|e| e.get("result").cloned())
        .ok_or_else(|| NO_ANSWER.to_owned())?;

    if text_at(&res, "/status") != "SUCCESS" {
        return Err(format!(
            "{} {}",
            text_at(&res, "/status"),
            text_at(&res, "/error")
        ));
    }

    answer(
        &structured(&res, text_at(&res, "/response")),
        usage(res.get("usage"), &["input_tokens"], "output_tokens"),
    )
}

fn read_pi(out: &str) -> Result<CompletionResult, String> {
    answer(out, None)
}

fn role(msg: &Value) -> &str {
    text_at(msg, "/role")
}

fn prompt_of(msgs: &[ChatMessage]) -> String {
    let system = msgs
        .iter()
        .filter(|m| m.role == ChatRole::System)
        .map(|m| m.content.clone());
    let rest = msgs
        .iter()
        .filter(|m| m.role != ChatRole::System)
        .map(|m| format!("{}: {}", m.role.as_str().to_uppercase(), m.content));

    system.chain(rest).collect::<Vec<String>>().join("\n\n")
}

fn turn_prompt(msgs: &[Value], tools: &[ToolSpec]) -> String {
    let lines = |vals: Vec<String>| vals.join("\n");
    let mut parts: Vec<String> = msgs
        .iter()
        .filter(|m| role(m) == "system")
        .map(|m| text_at(m, "/content").to_owned())
        .collect();

    parts.push(format!(
        "{TOOLS}\n{}",
        lines(tools.iter().map(|t| tool_json(t).to_string()).collect())
    ));
    parts.push(format!(
        "{HISTORY}\n{}",
        lines(
            msgs.iter()
                .filter(|m| role(m) != "system")
                .map(Value::to_string)
                .collect()
        )
    ));
    parts.push(REPLY.to_owned());

    parts.join("\n\n")
}

fn read_answer(content: &str, made: usize) -> Result<Turn, LlmError> {
    let msg = extract_json(content).map_err(|e| LlmError::message(e.message))?;

    if msg.get("tool_calls").is_none() && msg.get("content").is_none() {
        return Err(LlmError::message(
            "the answer was neither tool calls nor content",
        ));
    }

    let choice = obj(vec![("message", msg)]);
    let mut turn = read_turn(&obj(vec![("choices", Value::Array(vec![choice]))]))?;

    for (i, call) in turn.calls.iter_mut().enumerate() {
        call.id = format!("call_{}", made + i + 1);
    }

    Ok(turn)
}

fn on_path(bin: &str) -> Option<PathBuf> {
    let exts = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
    } else {
        String::new()
    };

    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|d| {
            exts.split(';')
                .map(|e| d.join(format!("{bin}{e}")))
                .collect::<Vec<PathBuf>>()
        })
        .find(|p| p.is_file())
}

struct Workdir(PathBuf);

impl Workdir {
    fn new() -> Result<Self, LlmError> {
        let dir =
            std::env::temp_dir().join(format!("bfm-harness-{}", uuid::Uuid::new_v4().simple()));
        let mut b = std::fs::DirBuilder::new();

        b.recursive(true);

        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);

        b.create(&dir)
            .map_err(|e| LlmError::message(format!("could not create {}: {e}", dir.display())))?;

        Ok(Self(dir))
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn feed(pipe: Option<ChildStdin>, bytes: &[u8]) -> Result<(), String> {
    if let Some(mut p) = pipe {
        let _ = p.write_all(bytes).await;
        let _ = p.shutdown().await;
    }

    Ok(())
}

async fn capped<R: AsyncRead + Unpin>(pipe: Option<R>) -> Result<String, String> {
    let mut buf = Vec::new();

    if let Some(p) = pipe {
        p.take(OUTPUT_CAP as u64 + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("output could not be read: {e}"))?;
    }

    if buf.len() > OUTPUT_CAP {
        return Err(format!("printed more than {OUTPUT_CAP} bytes"));
    }

    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn last_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct HarnessTransport {
    spec: &'static Spec,
    cmd: Option<String>,
    slots: Arc<Semaphore>,
}

impl HarnessTransport {
    #[must_use]
    pub fn new(spec: &'static Spec, cmd: Option<String>, concurrency: usize) -> Self {
        Self {
            spec,
            cmd,
            slots: Arc::new(Semaphore::new(concurrency.max(1))),
        }
    }

    pub fn bin(&self) -> Result<PathBuf, LlmError> {
        match &self.cmd {
            Some(cmd) => Ok(PathBuf::from(cmd)),
            None => on_path(self.spec.bin).ok_or_else(|| {
                LlmError::message(format!(
                    "{} was not found on PATH; install it or set llm_command to its path",
                    self.spec.bin
                ))
            }),
        }
    }

    #[must_use]
    pub fn describe(&self) -> String {
        match self.bin() {
            Ok(bin) => format!("{} CLI at {}", self.spec.provider, bin.display()),
            Err(e) => format!("{} CLI ({})", self.spec.provider, e.message),
        }
    }

    pub async fn version(&self) -> Result<String, LlmError> {
        let bin = self.bin()?;
        let mut cmd = Command::new(&bin);

        cmd.arg("--version").stdin(Stdio::null()).kill_on_drop(true);

        let out = tokio::time::timeout(VERSION_TIMEOUT, cmd.output())
            .await
            .map_err(|_| LlmError::message(format!("{} --version timed out", bin.display())))?
            .map_err(|e| LlmError::message(format!("could not start {}: {e}", bin.display())))?;
        let text = String::from_utf8_lossy(&out.stdout);

        match last_line(&text) {
            "" => Err(LlmError::message(format!(
                "{} --version printed nothing",
                bin.display()
            ))),
            line => Ok(line.to_owned()),
        }
    }

    fn command(&self, bin: &Path, dir: &Path, model: &str, schema: Option<&str>) -> Command {
        let mut cmd = Command::new(bin);

        cmd.args(self.spec.args);

        if !model.is_empty() {
            cmd.args([self.spec.model, model]);
        }

        if let (Some(flag), Some(schema)) = (self.spec.schema, schema) {
            cmd.args([flag, schema]);
        }

        for secret in &SECRET_ENV {
            cmd.env_remove(secret.name);
        }

        cmd.envs(self.spec.env.iter().copied())
            .env("ACLP_CONFIG_DIR", dir)
            .env("PWD", dir)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        cmd
    }

    fn fail(&self, what: &str, detail: &str) -> LlmError {
        let detail: String = scrub_text(detail).chars().take(DETAIL_CHARS).collect();

        LlmError::message(format!("{} {what}: {}", self.spec.provider, detail.trim()))
    }

    async fn run(
        &self,
        model: &str,
        prompt: &str,
        schema: Option<&str>,
        timeout_ms: u64,
        signal: Option<watch::Receiver<bool>>,
    ) -> Result<CompletionResult, LlmError> {
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|e| LlmError::message(e.to_string()))?;
        let bin = self.bin()?;
        let dir = Workdir::new()?;
        let mut child = self
            .command(&bin, &dir.0, model, schema)
            .spawn()
            .map_err(|e| LlmError::message(format!("could not start {}: {e}", bin.display())))?;
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let input = (self.spec.stdin)(prompt);
        let io = async {
            tokio::try_join!(
                feed(stdin, input.as_bytes()),
                capped(stdout),
                capped(stderr),
                async { child.wait().await.map_err(|e| e.to_string()) }
            )
        };
        let done = tokio::select! {
            r = io => r,
            () = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                Err(format!("timed out after {timeout_ms} ms"))
            }
            () = cancelled(signal) => Err("was cancelled".to_owned()),
        };
        let ((), out, err, status) = match done {
            Ok(done) => done,
            Err(why) => {
                let _ = child.kill().await;

                return Err(self.fail("failed", &why));
            }
        };
        let read = (self.spec.read)(&out);

        if status.success() {
            return read.map_err(|why| self.fail("failed", &why));
        }

        let exit = status
            .code()
            .map_or_else(|| "on a signal".to_owned(), |c| c.to_string());
        let detail = [read.err().unwrap_or_default().as_str(), last_line(&err)]
            .into_iter()
            .filter(|d| !d.is_empty() && *d != NO_ANSWER)
            .collect::<Vec<&str>>()
            .join("; ");

        Err(self.fail(&format!("exited {exit}"), &detail))
    }
}

impl Transport for HarnessTransport {
    fn complete<'a>(
        &'a self,
        req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let prompt = prompt_of(&req.messages);

            self.run(&req.model, &prompt, None, req.timeout_ms, req.signal)
                .await
        })
    }

    fn session<'a>(
        &'a self,
        req: SessionRequest,
    ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
        Box::pin(async move {
            let ses = ChatSession::new(req.spec, Arc::new(self.clone()), req.model, req.timeout_ms);

            Ok(Box::new(ses) as Box<dyn Session>)
        })
    }
}

impl TurnSource for HarnessTransport {
    fn turn<'a>(
        &'a self,
        req: TurnRequest<'a>,
    ) -> TransportFuture<'a, Result<(Turn, Option<CompletionUsage>), LlmError>> {
        Box::pin(async move {
            let prompt = turn_prompt(req.msgs, req.tools);
            let res = self
                .run(req.model, &prompt, Some(TURN_SCHEMA), req.timeout_ms, None)
                .await?;
            let made = req.msgs.iter().filter(|m| role(m) == "tool").count();

            Ok((read_answer(&res.content, made)?, res.usage))
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use crate::agent::{
        Event, Failure, Limits, Outcome, SessionSpec, Tool, ToolReply, ToolSet, run,
    };
    use crate::llm::{system_message, user_message};

    use super::*;

    struct Fake(PathBuf);

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Fake {
        fn new(body: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("bfm-fake-{}", uuid::Uuid::new_v4()));
            let script = format!(
                "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\necho $((n+1)) > \"$d/n\"\nprintf '%s\\n' \"$@\" > \"$d/argv\"\ncat > \"$d/stdin$n\"\npwd > \"$d/cwd\"\nls -A | wc -l > \"$d/files\"\nenv > \"$d/env\"\n{body}\n"
            );

            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(dir.join("cli"), script).unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(dir.join("cli"), std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));

            Self(dir)
        }

        fn transport(&self, provider: &str) -> HarnessTransport {
            let spec = spec(provider).unwrap_or_else(|| panic!("{provider} has no spec"));

            HarnessTransport::new(spec, Some(self.0.join("cli").display().to_string()), 2)
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
        }

        fn argv(&self) -> Vec<String> {
            let text = self.read("argv");

            text.strip_suffix('\n')
                .unwrap_or(&text)
                .split('\n')
                .map(str::to_owned)
                .collect()
        }
    }

    fn req(model: &str, timeout_ms: u64) -> TransportRequest {
        TransportRequest {
            model: model.to_owned(),
            job: None,
            messages: vec![system_message("be brief"), user_message("hi")],
            timeout_ms,
            signal: None,
        }
    }

    async fn failure(t: &HarnessTransport, timeout_ms: u64) -> String {
        t.complete(req("", timeout_ms))
            .await
            .err()
            .map(|e| e.message)
            .unwrap_or_default()
    }

    fn claude_result(fields: &str) -> String {
        format!(
            r#"cat <<'JSON'
{{"type":"result","subtype":"success","is_error":false,{fields},"usage":{{"input_tokens":4,"cache_read_input_tokens":6,"output_tokens":3}}}}
JSON"#
        )
    }

    #[tokio::test]
    async fn each_harness_runs_headless_with_its_tools_off_and_a_model_only_when_set() {
        let want: [(&str, &[&str]); 5] = [
            (
                "claude-code",
                &[
                    "-p",
                    "--output-format",
                    "json",
                    "--safe-mode",
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--disable-slash-commands",
                    "--no-session-persistence",
                ],
            ),
            (
                "codex",
                &[
                    "exec",
                    "--json",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--skip-git-repo-check",
                    "--sandbox",
                    "read-only",
                    "--disable",
                    "shell_tool",
                    "--disable",
                    "unified_exec",
                    "--disable",
                    "apps",
                    "--disable",
                    "plugins",
                    "--disable",
                    "multi_agent",
                    "--disable",
                    "hooks",
                    "--config",
                    "web_search=\"disabled\"",
                ],
            ),
            (
                "opencode",
                &["run", "--standalone", "--format", "json", "--archived"],
            ),
            (
                "agy",
                &[
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--disable-slash-commands",
                    "--settings",
                    AGY_DENY,
                ],
            ),
            (
                "pi",
                &[
                    "--print",
                    "--no-session",
                    "--no-tools",
                    "--no-mcp",
                    "--no-extensions",
                    "--no-skills",
                    "--no-prompt-templates",
                    "--no-context-files",
                ],
            ),
        ];

        assert_eq!(want.len(), SPECS.len());

        for (provider, args) in want {
            let fake = Fake::new("");
            let t = fake.transport(provider);
            let _ = t.complete(req("", 5000)).await;

            assert_eq!(fake.argv(), args, "{provider}");

            let _ = t.complete(req("m-1", 5000)).await;
            let mut with_model: Vec<&str> = args.to_vec();

            with_model.extend(["--model", "m-1"]);

            assert_eq!(fake.argv(), with_model, "{provider}");
            assert!(
                !fake.argv().iter().any(|a| {
                    ["dangerously", "bypass", "yolo", "--auto", "approve"]
                        .iter()
                        .any(|bad| a.contains(bad))
                }),
                "{provider}"
            );
        }
    }

    #[tokio::test]
    async fn the_prompt_goes_to_stdin_in_an_empty_private_directory_that_is_removed() {
        let fake = Fake::new(&claude_result(r#""result":" pong ""#));
        let res = fake.transport("claude-code").complete(req("", 5000)).await;

        assert_eq!(
            res.ok(),
            Some(CompletionResult {
                content: "pong".to_owned(),
                usage: Some(CompletionUsage {
                    input_tokens: Some(10.0),
                    output_tokens: Some(3.0)
                })
            })
        );
        assert_eq!(fake.read("stdin0"), "be brief\n\nUSER: hi");
        assert_eq!(fake.read("files").trim(), "0");

        let cwd = fake.read("cwd").trim().to_owned();

        assert!(cwd.contains("bfm-harness-"), "{cwd}");
        assert!(!Path::new(&cwd).exists());
        assert!(fake.read("env").contains("ACLP_CONFIG_DIR="));

        let _ = fake.transport("agy").complete(req("", 5000)).await;

        assert_eq!(
            fake.read("stdin1"),
            "{\"event\":\"user\",\"message\":{\"content\":\"be brief\\n\\nUSER: hi\"}}\n"
        );
    }

    #[test]
    fn the_child_loses_the_bfm_secrets_and_gains_the_spec_environment() {
        let fake = Fake::new("");
        let t = fake.transport("opencode");
        let cmd = t.command(Path::new("opencode"), Path::new("/w"), "", Some("{}"));
        let envs: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();

        for name in [
            "BFM_LLM_API_KEY",
            "BFM_EMBEDDING_API_KEY",
            "BFM_DATABASE_URL",
        ] {
            assert!(envs.contains(&(name.to_owned(), None)), "{name}");
        }

        assert!(envs.contains(&(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            Some(OPENCODE_DENY.to_owned())
        )));
        for name in ["ACLP_CONFIG_DIR", "PWD"] {
            assert!(
                envs.contains(&(name.to_owned(), Some("/w".to_owned()))),
                "{name}"
            );
        }
        assert_eq!(cmd.as_std().get_args().count(), 5);
    }

    #[tokio::test]
    async fn a_timeout_kills_the_child() {
        let fake = Fake::new("echo $$ > \"$d/pid\"\nexec sleep 30");
        let started = std::time::Instant::now();
        let msg = failure(&fake.transport("pi"), 400).await;

        assert_eq!(msg, "pi failed: timed out after 400 ms");
        assert!(started.elapsed() < Duration::from_secs(10));

        let alive = std::process::Command::new("kill")
            .args(["-0", fake.read("pid").trim()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());

        assert!(!alive);
    }

    #[tokio::test]
    async fn the_cancellation_signal_kills_the_child() {
        let fake = Fake::new("exec sleep 30");
        let (tx, rx) = watch::channel(false);
        let t = fake.transport("pi");
        let call = tokio::spawn(async move {
            t.complete(TransportRequest {
                signal: Some(rx),
                ..req("", 20_000)
            })
            .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let _ = tx.send(true);
        let msg = call
            .await
            .ok()
            .and_then(Result::err)
            .map(|e| e.message)
            .unwrap_or_default();

        assert_eq!(msg, "pi failed: was cancelled");
    }

    #[tokio::test]
    async fn output_over_the_cap_fails() {
        let fake = Fake::new("head -c 9000000 /dev/zero");
        let msg = failure(&fake.transport("pi"), 20_000).await;

        assert_eq!(
            msg,
            format!("pi failed: printed more than {OUTPUT_CAP} bytes")
        );
    }

    #[tokio::test]
    async fn a_nonzero_exit_carries_scrubbed_stderr() {
        let fake = Fake::new(
            "echo noise >&2\necho 'refused key sk-abcdefghijklmnopqrstuvwxyz0123' >&2\nexit 3",
        );
        let msg = failure(&fake.transport("codex"), 5000).await;

        assert_eq!(msg, "codex exited 3: refused key sk-abc\u{2026}");
    }

    #[test]
    fn each_reader_takes_the_final_text_and_the_reported_usage() {
        let used = |i: f64, o: f64| {
            Some(CompletionUsage {
                input_tokens: Some(i),
                output_tokens: Some(o),
            })
        };
        let ok = |content: &str, usage: Option<CompletionUsage>| {
            Ok(CompletionResult {
                content: content.to_owned(),
                usage,
            })
        };

        assert_eq!(
            read_claude(
                r#"{"is_error":false,"result":"x","structured_output":{"content":"y"},"usage":{"input_tokens":1,"output_tokens":2}}"#
            ),
            ok(r#"{"content":"y"}"#, used(1.0, 2.0))
        );
        assert_eq!(
            read_claude(r#"{"is_error":true,"result":"Not logged in"}"#),
            Err("Not logged in".to_owned())
        );
        assert_eq!(read_claude("warming up"), Err(NO_ANSWER.to_owned()));
        assert_eq!(
            read_codex(
                "{\"type\":\"error\",\"message\":\"reconnecting\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"pong\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":9,\"cached_input_tokens\":5,\"output_tokens\":1}}"
            ),
            ok("pong", used(9.0, 1.0))
        );
        assert_eq!(
            read_codex(r#"{"type":"turn.failed","error":{"message":"unsupported model"}}"#),
            Err("unsupported model".to_owned())
        );
        assert_eq!(
            read_codex(r#"{"type":"error","message":"not signed in"}"#),
            Err("not signed in".to_owned())
        );
        assert_eq!(
            read_opencode(
                "{\"type\":\"text\",\"part\":{\"text\":\"po\"}}\n{\"type\":\"text\",\"part\":{\"text\":\"ng\"}}\n{\"type\":\"step_finish\",\"part\":{\"tokens\":{\"input\":7,\"output\":2}}}\n{\"type\":\"step_finish\",\"part\":{\"tokens\":{\"input\":1,\"output\":1}}}"
            ),
            ok("pong", used(8.0, 3.0))
        );
        assert_eq!(
            read_opencode(r#"{"type":"error","error":{"type":"unknown","message":"no provider"}}"#),
            Err("no provider".to_owned())
        );
        assert_eq!(
            read_agy(
                "{\"event\":\"init\"}\n{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"pong\\n\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}"
            ),
            ok("pong", used(5.0, 1.0))
        );
        assert_eq!(
            read_agy(
                r#"{"event":"result","result":{"status":"ERROR","response":"","error":"authentication required"}}"#
            ),
            Err("ERROR authentication required".to_owned())
        );
        assert_eq!(read_pi(" pong\n"), ok("pong", None));
        assert_eq!(read_pi("\n"), Err(NO_ANSWER.to_owned()));
    }

    fn add_tool() -> ToolSpec {
        ToolSpec {
            name: "add".to_owned(),
            desc: "add a note".to_owned(),
            schema: serde_json::from_str::<Value>(
                r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}"#,
            )
            .unwrap_or(Value::Null),
        }
    }

    async fn session(fake: &Fake) -> Box<dyn Session> {
        fake.transport("claude-code")
            .session(SessionRequest {
                spec: SessionSpec {
                    system: "extract".to_owned(),
                    tools: vec![add_tool()],
                },
                model: String::new(),
                job: None,
                timeout_ms: 5000,
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn a_tool_turn_then_a_text_turn_yields_the_chat_session_events() {
        let calls = claude_result(
            r#""result":"","structured_output":{"tool_calls":[{"id":"x","function":{"name":"add","arguments":{"text":"a"}}},{"function":{"name":"add","arguments":"{\"text\":\"b\"}"}}]}"#,
        );
        let text = claude_result(r#""result":"```json\n{\"content\":\"all done\"}\n```""#);
        let fake = Fake::new(&format!(
            "if [ \"$n\" = 0 ]; then\n{calls}\nelse\n{text}\nfi"
        ));
        let mut ses = session(&fake).await;
        let mut events = Vec::new();

        ses.send("hello".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        for _ in 0..3 {
            events.push(ses.next().await.unwrap_or_else(|e| panic!("{e}")));
        }

        for id in ["call_1", "call_2"] {
            let res = ToolReply {
                ok: id == "call_1",
                text: format!("r-{id}"),
            };

            ses.reply(id, res).await.unwrap_or_else(|e| panic!("{e}"));
        }

        for _ in 0..3 {
            events.push(ses.next().await.unwrap_or_else(|e| panic!("{e}")));
        }

        let usage = Event::Usage(CompletionUsage {
            input_tokens: Some(10.0),
            output_tokens: Some(3.0),
        });
        let call = |id: &str, text: &str| Event::ToolCall {
            id: id.to_owned(),
            name: "add".to_owned(),
            args: obj(vec![("text", s(text))]),
        };

        assert_eq!(
            events,
            [
                usage.clone(),
                call("call_1", "a"),
                call("call_2", "b"),
                usage,
                Event::Text("all done".to_owned()),
                Event::Done
            ]
        );

        let argv = fake.argv();

        assert_eq!(argv[argv.len() - 2..], ["--json-schema", TURN_SCHEMA]);

        let first = fake.read("stdin0");
        let second = fake.read("stdin1");

        assert!(first.starts_with("extract\n\n"), "{first}");
        assert!(first.contains(r#""name":"add","description":"add a note""#));
        assert!(first.contains(r#"{"role":"user","content":"hello"}"#));
        assert!(first.ends_with(REPLY));
        assert!(
            second.contains(r#""tool_calls":[{"id":"call_1""#),
            "{second}"
        );
        assert!(second.contains(r#"{"role":"tool","tool_call_id":"call_1","content":"r-call_1"}"#));
        assert!(
            second
                .contains(r#"{"role":"tool","tool_call_id":"call_2","content":"error: r-call_2"}"#)
        );
    }

    #[tokio::test]
    async fn a_malformed_answer_reaches_the_loop_as_a_backend_failure() {
        let fake = Fake::new(&claude_result(r#""result":"I will not answer in JSON""#));
        let mut ses = session(&fake).await;
        let tools: ToolSet<Vec<String>> = ToolSet::new(vec![Tool::new(
            add_tool(),
            false,
            |_: &mut Vec<String>, _: &Value| Ok("added".to_owned()),
        )]);
        let limits = Limits {
            max_steps: 4,
            deadline_ms: 5000,
            max_consecutive_errors: 2,
        };
        let out = run(
            &mut *ses,
            &tools,
            Vec::new(),
            "go".to_owned(),
            &limits,
            None,
        )
        .await;

        assert!(matches!(
            out,
            Outcome::Failed { reason: Failure::Backend(ref m), .. }
                if m == "model response contained no parseable JSON"
        ));
        assert_eq!(
            read_answer(r#"{"note":"x"}"#, 0).err().map(|e| e.message),
            Some("the answer was neither tool calls nor content".to_owned())
        );
        assert_eq!(
            read_answer(r#"{"tool_calls":[{"name":"add"}]}"#, 0)
                .err()
                .map(|e| e.message),
            Some("tool call carried no function".to_owned())
        );
    }

    #[test]
    fn the_binary_is_llm_command_or_the_standard_name_on_path() {
        let spec = spec("claude-code").unwrap_or_else(|| panic!("no spec"));
        let named = HarnessTransport::new(spec, Some("/opt/claude".to_owned()), 1);

        assert_eq!(named.bin().ok(), Some(PathBuf::from("/opt/claude")));
        assert_eq!(named.describe(), "claude-code CLI at /opt/claude");
        assert!(on_path("sh").is_some_and(|p| p.is_absolute()));
        assert_eq!(on_path("bfm-no-such-harness"), None);
    }

    #[tokio::test]
    async fn the_version_is_the_line_the_binary_prints() {
        let fake = Fake::new("echo '2.1.0 (Fake Code)'");

        assert_eq!(
            fake.transport("claude-code").version().await.ok(),
            Some("2.1.0 (Fake Code)".to_owned())
        );
    }
}
