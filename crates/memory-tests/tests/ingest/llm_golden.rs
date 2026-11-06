//! The LLM-client golden lane (END-1099 U9; KTD-9).
//!
//! `fixtures/ingest/llm-cases.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-llm-fixture.mjs` (needs
//! `pnpm install`; the codex transport imports `cross-spawn` through the cost
//! meter). This lane replays it:
//!
//! - `extractJson` accept/refuse cases;
//! - the event-stream readers: `summarizeFailure` ranking and unwrapping,
//!   `summarizeStderr`, `turnFailed`, `parseUsage`;
//! - `probeLogin`'s three answers and its invocation shape, through a
//!   scripted spawner;
//! - the OpenAI transport's pure halves (URL join, headers, content/usage
//!   readers, `describeFailure`);
//! - the OpenAI request over a real socket: a local stub server records what
//!   the transport sent (path, method, headers, body) and the recorded
//!   request/response pair must match;
//! - the Codex transport over a real subprocess: stub executables stand in
//!   for `codex`, proving the argv, the `CODEX_HOME` environment, the
//!   `--output-last-message` file read, the usage parse and the failure
//!   message with its exit code.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use memory_core::js_json::JsonValue;
use memory_service::llm::codex::{
    CodexTransport, CodexTransportOptions, LoginStatus, ProbeLoginOptions, ProcessSpawner,
    SpawnResult, Spawner, parse_usage, probe_login, summarize_failure, summarize_stderr,
    turn_failed,
};
use memory_service::llm::openai::{
    OpenAiTransport, build_headers, chat_completions_url, describe_failure, read_content,
    read_usage,
};
use memory_service::llm::{
    ChatMessage, ChatRole, CompletionUsage, LlmError, Transport, TransportFuture, TransportRequest,
    extract_json,
};
use memory_tests::temp_dir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/llm-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn opt_number(value: &JsonValue, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(JsonValue::Number(number)) => Some(*number),
        _ => None,
    }
}

fn role_of(text: &str) -> ChatRole {
    match text {
        "system" => ChatRole::System,
        "user" => ChatRole::User,
        "assistant" => ChatRole::Assistant,
        other => panic!("unknown role {other}"),
    }
}

#[test]
fn the_recorded_extract_json_cases_replay() {
    for case in array(&fixture(), "extractJson") {
        let input = text(case, "input");
        let result = extract_json(input);
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(result.is_ok(), recorded_ok, "{input}");
        if recorded_ok {
            let value = result.unwrap_or_else(|error| panic!("{input}: {error}"));
            assert_eq!(
                value.to_json_string(),
                field(case, "value").to_json_string(),
                "{input}"
            );
        } else {
            let error = result.err().unwrap_or_else(|| panic!("{input}: accepted"));
            assert_eq!(error.message, text(case, "message"), "{input}");
        }
    }
}

#[test]
fn the_recorded_event_stream_readers_replay() {
    let fixture = fixture();
    for case in array(field(&fixture, "codex"), "events") {
        let name = text(case, "name");
        let stdout = text(case, "stdout");
        let stderr = text(case, "stderr");
        assert_eq!(
            turn_failed(stdout),
            field(case, "turnFailed").as_bool().unwrap_or(false),
            "{name}: turnFailed"
        );
        assert_eq!(
            summarize_failure(stdout, stderr),
            text(case, "summary"),
            "{name}"
        );
        assert_eq!(
            summarize_stderr(stderr),
            text(case, "stderrSummary"),
            "{name}"
        );
        let usage = parse_usage(stdout);
        let recorded = field(case, "usage");
        assert_eq!(
            usage.input_tokens,
            opt_number(recorded, "inputTokens"),
            "{name}: input"
        );
        assert_eq!(
            usage.output_tokens,
            opt_number(recorded, "outputTokens"),
            "{name}: output"
        );
        assert_eq!(
            usage.cached_input_tokens,
            opt_number(recorded, "cachedInputTokens"),
            "{name}: cached"
        );
    }
}

/// One recorded invocation: executable, argv, stdin and environment.
type Invocation = (String, Vec<String>, String, BTreeMap<String, String>);

/// A spawner that answers from a script and records every invocation.
struct ScriptedSpawner {
    result: Mutex<Option<Result<SpawnResult, LlmError>>>,
    invocations: Mutex<Vec<Invocation>>,
}

impl ScriptedSpawner {
    fn new(code: Option<i32>, stdout: String, stderr: String) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(Some(Ok(SpawnResult {
                code,
                stdout,
                stderr,
            }))),
            invocations: Mutex::new(Vec::new()),
        })
    }
}

impl Spawner for ScriptedSpawner {
    fn spawn<'a>(
        &'a self,
        executable: &'a str,
        args: &'a [String],
        input: &'a str,
        env: &'a BTreeMap<String, String>,
        _timeout_ms: u64,
        _signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> TransportFuture<'a, Result<SpawnResult, LlmError>> {
        Box::pin(async move {
            if let Ok(mut invocations) = self.invocations.lock() {
                invocations.push((
                    executable.to_owned(),
                    args.to_vec(),
                    input.to_owned(),
                    env.clone(),
                ));
            }
            let mut result = self
                .result
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match result.take() {
                Some(result) => result,
                None => Err(LlmError::message("the scripted spawner has no answer left")),
            }
        })
    }
}

#[tokio::test]
async fn the_recorded_login_cases_replay_through_the_spawner() {
    let fixture = fixture();
    for case in array(&fixture, "login") {
        let name = text(case, "name");
        let spawner = ScriptedSpawner::new(
            Some(
                field(case, "code")
                    .as_f64()
                    .unwrap_or_else(|| panic!("{name}: code")) as i32,
            ),
            text(case, "stdout").to_owned(),
            text(case, "stderr").to_owned(),
        );
        let status = probe_login(&ProbeLoginOptions {
            executable: "codex".to_owned(),
            codex_home: "/tmp/codex-home".to_owned(),
            spawner: Arc::clone(&spawner) as Arc<dyn Spawner>,
        })
        .await;
        let recorded = field(case, "status");
        assert_eq!(
            status,
            LoginStatus {
                authenticated: field(recorded, "authenticated").as_bool().unwrap_or(false),
                subscription: field(recorded, "subscription").as_bool().unwrap_or(false),
                detail: text(recorded, "detail").to_owned(),
            },
            "{name}"
        );
        let invocation = field(case, "invocation");
        let recorded_args: Vec<String> = array(invocation, "args")
            .iter()
            .map(|arg| arg.as_str().unwrap_or_default().to_owned())
            .collect();
        let invocations = spawner
            .invocations
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (executable, args, input, env) =
            invocations.first().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(*executable, text(invocation, "executable"), "{name}");
        assert_eq!(*args, recorded_args, "{name}");
        assert_eq!(*input, text(invocation, "input"), "{name}");
        assert_eq!(
            env.get("CODEX_HOME").map(String::as_str),
            Some(text(invocation, "codexHome")),
            "{name}"
        );
    }
}

#[test]
fn the_recorded_openai_pure_cases_replay() {
    let fixture = fixture();
    let openai = field(&fixture, "openai");
    for case in array(openai, "urls") {
        let base = text(case, "baseUrl");
        let result = chat_completions_url(base);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{base}"
        );
        if let Ok(url) = result {
            assert_eq!(url, text(case, "url"), "{base}");
        }
    }
    for case in array(openai, "headers") {
        let key = field(case, "apiKey").as_str();
        let recorded = field(case, "headers");
        let expected: Vec<(String, String)> = recorded
            .as_object()
            .unwrap_or(&[])
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_owned()))
            .collect();
        let mut actual = build_headers(key);
        actual.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(actual, expected, "{:?}", key);
    }
    for case in array(openai, "contents") {
        let name = text(case, "name");
        let payload = field(case, "payload");
        let result = read_content(payload);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{name}"
        );
        match result {
            Ok(content) => assert_eq!(content, text(case, "content"), "{name}"),
            Err(error) => assert_eq!(error.message, text(case, "message"), "{name}"),
        }
    }
    for case in array(openai, "usage") {
        let name = text(case, "name");
        let usage = read_usage(field(case, "payload"));
        let recorded = field(case, "usage");
        let expected = match recorded {
            JsonValue::Null => None,
            other => Some(CompletionUsage {
                input_tokens: opt_number(other, "inputTokens"),
                output_tokens: opt_number(other, "outputTokens"),
            }),
        };
        assert_eq!(usage, expected, "{name}");
    }
    for case in array(openai, "failures") {
        let message = describe_failure(
            field(case, "status").as_f64().unwrap_or(0.0) as u16,
            text(case, "body"),
        );
        assert_eq!(message, text(case, "message"), "{}", text(case, "name"));
    }
}

#[tokio::test]
async fn the_recorded_openai_requests_go_out_over_a_real_socket() {
    // `reqwest` is built with `rustls-no-provider`; the workspace's `ring`
    // provider has to be installed as the process default once. The bench
    // runner exposes exactly that step, so the lane reuses it rather than
    // growing a new dev-dependency edge.
    memory_bench::replay::install_crypto_provider();
    let fixture = fixture();
    for case in array(field(&fixture, "openai"), "requests") {
        let name = text(case, "name");
        let recorded_sent = field(case, "sent");
        let recorded_url = text(recorded_sent, "url");
        let recorded_path = {
            // The path half of the recorded url, without pulling a URL crate
            // into the lane: after "scheme://host" the first "/" starts it.
            let after_scheme = recorded_url.split_once("://").map(|(_, rest)| rest);
            after_scheme
                .and_then(|rest| rest.find('/').map(|at| rest[at..].to_owned()))
                .unwrap_or_else(|| "/".to_owned())
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let address = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let captured = Arc::new(Mutex::new(None::<String>));
        let captured_for_task = Arc::clone(&captured);
        let answer = r#"{"choices":[{"message":{"content":"the answer"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = vec![0u8; 8192];
                let mut request = String::new();
                loop {
                    match socket.read(&mut buffer).await {
                        Ok(0) => break,
                        Ok(read) => {
                            request.push_str(&String::from_utf8_lossy(&buffer[..read]));
                            if request.contains("\r\n\r\n") {
                                let header_end = request.find("\r\n\r\n").unwrap_or(0) + 4;
                                let head = &request[..header_end];
                                let length = head
                                    .lines()
                                    .find_map(|line| {
                                        let lower = line.to_lowercase();
                                        lower
                                            .strip_prefix("content-length:")
                                            .map(|rest| rest.trim().parse::<usize>().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if request.len() >= header_end + length {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Ok(mut slot) = captured_for_task.lock() {
                    *slot = Some(request.clone());
                }
                let body = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        // The recorded bases carry a `/v1` prefix; serve the stub under the
        // same path so the request line is comparable.
        let base_url = format!("http://{address}/v1");
        let transport =
            OpenAiTransport::connect(&base_url, field(case, "apiKey").as_str().map(str::to_owned))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        let request = field(case, "request");
        let messages: Vec<ChatMessage> = array(request, "messages")
            .iter()
            .map(|message| ChatMessage {
                role: role_of(text(message, "role")),
                content: text(message, "content").to_owned(),
            })
            .collect();
        let result = transport
            .complete(TransportRequest {
                model: text(request, "model").to_owned(),
                messages,
                timeout_ms: field(request, "timeoutMs")
                    .as_f64()
                    .unwrap_or_else(|| panic!("{name}: timeout"))
                    as u64,
                signal: None,
            })
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));

        // The response half: the recorded result, read through the same
        // readers the transport uses.
        let recorded_result = field(case, "result");
        assert_eq!(result.content, text(recorded_result, "content"), "{name}");
        assert_eq!(
            result.usage.as_ref().and_then(|usage| usage.input_tokens),
            opt_number(field(recorded_result, "usage"), "inputTokens"),
            "{name}: input tokens"
        );

        // The request half: the recorded path, method, headers and body.
        assert_eq!(
            transport.url(),
            format!("{base_url}/chat/completions"),
            "{name}: url join"
        );
        let captured = captured
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_else(|| panic!("{name}: no request captured"));
        let request_line = captured.lines().next().unwrap_or_default();
        assert_eq!(
            request_line,
            format!("POST {recorded_path} HTTP/1.1"),
            "{name}"
        );
        let recorded_headers = field(recorded_sent, "headers");
        for (header, value) in recorded_headers.as_object().unwrap_or(&[]) {
            let expected = format!(
                "{header}: {value}",
                value = value.as_str().unwrap_or_default()
            );
            let found = captured
                .lines()
                .any(|line| line.to_lowercase() == expected.to_lowercase());
            assert!(found, "{name}: header {expected} not sent");
        }
        let body_start = captured.find("\r\n\r\n").unwrap_or(0) + 4;
        let body = JsonValue::from_json_str(captured[body_start..].trim())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            body.to_json_string(),
            field(recorded_sent, "body").to_json_string(),
            "{name}: body"
        );
    }
}

fn write_script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap_or_else(|error| panic!("{error}"));
    let mut permissions = std::fs::metadata(&path)
        .unwrap_or_else(|error| panic!("{error}"))
        .permissions();
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap_or_else(|error| panic!("{error}"));
    path
}

fn transport_with(executable: PathBuf, codex_home: &str) -> CodexTransport {
    CodexTransport::new(CodexTransportOptions {
        data_dir: None,
        executable: executable.to_string_lossy().into_owned(),
        codex_home: codex_home.to_owned(),
        reasoning_effort: None,
        spawner: Arc::new(ProcessSpawner),
    })
}

#[tokio::test]
async fn the_codex_transport_runs_a_real_subprocess_and_reads_its_output() {
    let dir = temp_dir("memory-codex-stub");
    let marker = dir.path().join("codex-home.txt");
    let executable = write_script(
        dir.path(),
        "codex-ok.sh",
        &format!(
            r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out="$2"; shift 2;;
    *) shift;;
  esac
done
echo '{{"type":"turn.completed","usage":{{"input_tokens":5,"output_tokens":2}}}}'
printf '  the answer from codex  ' > "$out"
printf '%s' "$CODEX_HOME" > "{marker}"
exit 0
"#,
            marker = marker.display()
        ),
    );
    let transport = transport_with(executable, "/tmp/codex-home-recording");
    let result = transport
        .complete(TransportRequest {
            model: "gpt-5.5".to_owned(),
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: "hello".to_owned(),
            }],
            timeout_ms: 10_000,
            signal: None,
        })
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(result.content, "the answer from codex");
    assert_eq!(
        result.usage,
        Some(CompletionUsage {
            input_tokens: Some(5.0),
            output_tokens: Some(2.0)
        })
    );
    // The host's codex home is exported to the subprocess, not inherited from
    // the parent environment.
    let home = std::fs::read_to_string(&marker).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(home, "/tmp/codex-home-recording");

    // A failing exit with an error event reports the ranked message and code.
    let failing = write_script(
        dir.path(),
        "codex-fail.sh",
        "#!/bin/sh\necho '{\"type\":\"error\",\"message\":\"unsupported model\"}'\necho 'detail failed' >&2\nexit 1\n",
    );
    let transport = transport_with(failing, "/tmp/codex-home");
    let error = transport
        .complete(TransportRequest {
            model: "gpt-5.5".to_owned(),
            messages: vec![],
            timeout_ms: 10_000,
            signal: None,
        })
        .await
        .err()
        .unwrap_or_else(|| panic!("expected a failure"));
    assert_eq!(
        error.message,
        "codex exec failed (exit 1): unsupported model"
    );

    // A timeout kills the subprocess and names the budget.
    let hanging = write_script(dir.path(), "codex-hang.sh", "#!/bin/sh\nsleep 5\n");
    let transport = transport_with(hanging, "/tmp/codex-home");
    let error = transport
        .complete(TransportRequest {
            model: "gpt-5.5".to_owned(),
            messages: vec![],
            timeout_ms: 150,
            signal: None,
        })
        .await
        .err()
        .unwrap_or_else(|| panic!("expected a timeout"));
    assert_eq!(error.message, "codex exec exceeded 150ms");
}
