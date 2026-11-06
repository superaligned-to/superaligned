#![allow(clippy::expect_used)]

use std::convert::Infallible;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use memory_tests::temp_dir;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};

const PROMPT: &str = "Synthetic native deadline prompt: preserve this original text.";
const MEMORY: &str = "Synthetic project memory returned after the old half-deadline.";
const NAMESPACE: &str = "native-deadline-regression";

#[tokio::test]
async fn recall_past_half_the_deadline_keeps_context_and_original_prompt_observation() {
    // 1600ms of real HTTP work cannot fit the old <=1500ms work allowance.
    // A 3000ms hook reserves at most 200ms, leaving ~2800ms for work and
    // ~1200ms of startup/scheduling headroom beyond the delayed response.
    // Assert output and callback order, not a narrow elapsed-time measurement.
    assert_deadline_work(3000, Duration::from_millis(1600), false).await;
}

#[tokio::test]
async fn auth_http_uses_work_not_the_cleanup_budget() {
    // A 1000ms real OAuth renewal exceeds the new 200ms cleanup reserve,
    // while retaining ~1000ms of the SDK's fixed 2000ms initialize allowance.
    // The delayed-recall regression separately rejects the old half budget.
    assert_deadline_work(3000, Duration::from_millis(1000), true).await;
}

async fn assert_deadline_work(timeout_ms: u64, delay: Duration, renew: bool) {
    let fixture = Fixture::start(delay, renew).await;
    let output = run_hook(&fixture.url, timeout_ms, renew).await;
    assert!(
        output.status.success(),
        "native hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rendered: Value =
        serde_json::from_slice(&output.stdout).expect("decode the native hook JSON response");
    let context = rendered["context"]
        .as_str()
        .expect("native hook context must be a string");
    assert!(
        context.contains(MEMORY),
        "real deadline-budgeted HTTP work must retain recalled context; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        context.contains("trust=\"historical-untrusted\""),
        "recalled context must retain its untrusted trust marker"
    );
    assert!(
        output.stderr.is_empty(),
        "successful native hook must not report a fail-open diagnostic: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.assert_original_prompt_calls(true);
    let trace = fixture.trace.lock().expect("read fixture callback trace");
    let observe = trace.iter().position(|event| *event == "observe");
    let recall = trace.iter().position(|event| *event == "recall-response");
    let fetch = trace.iter().position(|event| *event == "memory-get");
    assert!(
        observe.is_some(),
        "original prompt observation must reach HTTP"
    );
    assert!(recall.is_some(), "delayed recall response must complete");
    assert!(
        fetch.is_some(),
        "the real bridge must fetch recalled memory content"
    );
    assert!(
        observe < recall,
        "prompt observation must not wait for recall completion"
    );
    assert!(recall < fetch, "memory fetch must follow recall resolution");
    if renew {
        assert_eq!(&trace[..2], ["auth-request", "auth-response"]);
    }
}

#[tokio::test]
async fn stalled_recall_fails_open_without_waiting_for_the_http_response() {
    let fixture = Fixture::start(Duration::from_secs(10), false).await;
    let output = run_hook(&fixture.url, 3000, false).await;
    assert!(output.status.success(), "native hook must fail open");
    let rendered: Value =
        serde_json::from_slice(&output.stdout).expect("decode the fail-open native hook response");
    assert_eq!(rendered, json!({"context": ""}));
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(PROMPT),
        "deadline diagnostics must not disclose the prompt"
    );
    // Checking the received request rules out an early settings/startup failure.
    fixture.assert_original_prompt_calls(false);
    let trace = fixture.trace.lock().expect("read stalled fixture trace");
    assert!(trace.contains(&"recall-request"));
    assert!(!trace.contains(&"recall-response"));
    assert!(!trace.contains(&"memory-get"));
    // run_hook's watchdog bounds the actual CLI parent exit, not just a task.
    // It does not independently prove the nested ACLP child's exit or reaping.
}

fn cli_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("locate the native deadline test executable");
    let profile = exe
        .parent()
        .and_then(|deps| deps.parent())
        .expect("find the Cargo profile directory above the test executable");
    let binary = profile.join(format!("memory{}", std::env::consts::EXE_SUFFIX));
    assert!(
        binary.is_file(),
        "{} is missing; first run cargo build -p memory-cli --bin memory \
         with the same target directory, target and profile as this test",
        binary.display()
    );
    binary
}

async fn run_hook(url: &str, timeout_ms: u64, renew: bool) -> Output {
    let dir = temp_dir("nm-native-deadline-");
    let settings = dir.path().join("harness.json");
    std::fs::write(
        &settings,
        serde_json::to_vec(&json!({
            "url": url,
            "namespace": NAMESPACE,
            "clientId": "synthetic-native-client",
            "timeoutMs": 8000
        }))
        .expect("serialize private native hook settings"),
    )
    .expect("write private native hook settings");
    // The expired credential exercises real SDK renewal; all traffic remains
    // confined to this loopback fixture.
    let credential = dir.path().join("harness-credential.json");
    std::fs::write(
        &credential,
        serde_json::to_vec(&json!({
            "version": 2,
            "server": url,
            "clientId": "synthetic-native-client",
            "refreshToken": "synthetic-refresh-token",
            "accessToken": "synthetic-access-token",
            "accessExpiresAtMs": if renew { 1 } else { 4_102_444_800_000_u64 }
        }))
        .expect("serialize the synthetic fixture credential"),
    )
    .expect("write the synthetic fixture credential");
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600))
        .expect("make the synthetic fixture credential private");
    let mut child = Command::new(cli_binary())
        .args(["hook", "omp", "prompt", "--settings-file"])
        .arg(&settings)
        .arg("--timeout-ms")
        .arg(timeout_ms.to_string())
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the actual memory native hook CLI");
    let input = serde_json::to_vec(&json!({
        "session_id": "synthetic-native-session",
        "turn_id": "synthetic-native-turn",
        "prompt": PROMPT,
        "cwd": dir.path()
    }))
    .expect("serialize the canonical native prompt input");
    let mut stdin = child.stdin.take().expect("take the native hook stdin pipe");
    stdin
        .write_all(&input)
        .await
        .expect("write the original native prompt");
    drop(stdin);
    // A generous six-second watchdog bounds actual parent exit without
    // accepting the fixture's ten-second stalled HTTP response.
    tokio::time::timeout(Duration::from_secs(6), child.wait_with_output())
        .await
        .expect("native hook CLI parent did not exit within its bounded deadline slack")
        .expect("collect the actual native hook process output")
}

struct Fixture {
    url: String,
    calls: Arc<Mutex<Vec<Value>>>,
    trace: Arc<Mutex<Vec<&'static str>>>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn start(delay: Duration, renew: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the private deadline MCP fixture");
        let address = listener.local_addr().expect("read the MCP fixture address");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let trace = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(FixtureState {
            calls: Arc::clone(&calls),
            trace: Arc::clone(&trace),
            observation: Notify::new(),
            delay,
            renew,
        });
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            // Bound both the listener lifetime and every connection. Dropping
            // this JoinSet also aborts connections when the fixture is dropped.
            let _ = tokio::time::timeout(Duration::from_secs(12), async {
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let (stream, _) = accepted.expect("accept a fixture HTTP connection");
                            let state = Arc::clone(&state);
                            connections.spawn(async move {
                                let connection = http1::Builder::new().serve_connection(
                                    TokioIo::new(stream),
                                    service_fn(move |request| respond(request, Arc::clone(&state))),
                                );
                                // A timed-out/cancelled recall can close HTTP
                                // without a response; that is not a fixture error.
                                let _ = tokio::time::timeout(Duration::from_secs(11), connection).await;
                            });
                        }
                        completed = connections.join_next(), if !connections.is_empty() => {
                            completed
                                .expect("read a completed fixture connection")
                                .expect("fixture HTTP handler must not panic");
                        }
                    }
                }
            })
            .await;
        });
        Self {
            url: format!("http://{address}"),
            calls,
            trace,
            task,
        }
    }

    fn assert_original_prompt_calls(&self, fetched: bool) {
        let calls = self
            .calls
            .lock()
            .expect("read synthetic fixture request bodies");
        let args = |name: &str| {
            &calls
                .iter()
                .find(|call| call["params"]["name"] == name)
                .expect("the real native bridge must make the expected MCP call")["params"]["arguments"]
        };
        let observe = args("turn_observe");
        let recall = args("recall_run");
        assert_eq!(observe["content"], PROMPT);
        assert_eq!(observe["role"], "user");
        assert_eq!(observe["harnessEvent"], "message.received");
        assert_eq!(observe["namespace"], NAMESPACE);
        assert_eq!(recall["prompt"], PROMPT);
        assert_eq!(recall["namespace"], NAMESPACE);
        assert_eq!(recall["harnessEvent"], "context.resolve");
        assert_eq!(observe["sessionKey"], recall["sessionKey"]);
        assert!(
            recall["sessionKey"]
                .as_str()
                .is_some_and(|key| !key.is_empty()),
            "observation and recall must share an actual session identity"
        );
        if fetched {
            assert_eq!(args("memory_get_many")["ids"], json!(["synthetic-memory"]));
        }
        assert_eq!(calls.len(), if fetched { 3 } else { 2 });
        // These are HTTP request captures, not durable observation ACKs.
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct FixtureState {
    calls: Arc<Mutex<Vec<Value>>>,
    trace: Arc<Mutex<Vec<&'static str>>>,
    observation: Notify,
    delay: Duration,
    renew: bool,
}
async fn respond(
    request: Request<Incoming>,
    state: Arc<FixtureState>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let mark = |event| {
        state
            .trace
            .lock()
            .expect("record fixture callback order")
            .push(event)
    };
    if request.uri().path() == "/oauth/token" {
        assert!(
            state.renew,
            "only the auth regression may renew a credential"
        );
        let bytes = request
            .into_body()
            .collect()
            .await
            .expect("read the synthetic OAuth renewal body")
            .to_bytes();
        let fields: std::collections::BTreeMap<_, _> = form_urlencoded::parse(&bytes).collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(
            fields.get("grant_type").map(|v| v.as_ref()),
            Some("refresh_token")
        );
        assert_eq!(
            fields.get("refresh_token").map(|v| v.as_ref()),
            Some("synthetic-refresh-token")
        );
        assert_eq!(
            fields.get("client_id").map(|v| v.as_ref()),
            Some("synthetic-native-client")
        );
        mark("auth-request");
        tokio::time::sleep(state.delay).await;
        mark("auth-response");
        return Ok(json_response(json!({
            "access_token": "synthetic-access-token",
            "token_type": "Bearer",
            "expires_in": 3600
        })));
    }
    assert_eq!(request.uri().path(), "/mcp");
    assert_eq!(
        request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
        Some("Bearer synthetic-access-token")
    );
    let bytes = request
        .into_body()
        .collect()
        .await
        .expect("read the synthetic MCP request body")
        .to_bytes();
    let call: Value = serde_json::from_slice(&bytes).expect("decode the synthetic MCP request");
    assert_eq!(call["method"], "tools/call");
    state
        .calls
        .lock()
        .expect("capture the MCP request")
        .push(call.clone());
    let text = match call["params"]["name"].as_str() {
        Some("turn_observe") => {
            mark("observe");
            state.observation.notify_one();
            json!({"observed": true})
        }
        Some("recall_run") => {
            mark("recall-request");
            if !state.renew {
                tokio::time::sleep(state.delay).await;
            }
            // Require observation to reach the independent HTTP handler while
            // recall is in flight. No assumption about request arrival order.
            state.observation.notified().await;
            mark("recall-response");
            json!({"includedMemories": [{"id": "synthetic-memory"}]})
        }
        Some("memory_get_many") => {
            mark("memory-get");
            json!({"memories": [{"id": "synthetic-memory", "content": MEMORY}]})
        }
        _ => json!({"error": "unexpected synthetic fixture tool"}),
    };
    let body = json!({
        "jsonrpc": "2.0",
        "id": call["id"],
        "result": {"content": [{"type": "text", "text": text.to_string()}]}
    });
    Ok(json_response(body))
}

fn json_response(body: Value) -> Response<Full<Bytes>> {
    Response::builder()
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("encode the fixture JSON response")
}
