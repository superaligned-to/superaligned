#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::InputSubmittedParams;
use aclp::{Callbacks, Server, ServerOptions};
use memory_server::aclp::{ContextItem, ContextReply, context_schema, prompt};
use memory_tests::temp_dir;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;

const PROMPT: &str = "Synthetic native deadline prompt: preserve this original text.";
const MEMORY: &str = "Synthetic project memory returned after the old half-deadline.";
const NAMESPACE: &str = "native-deadline-regression";

#[tokio::test]
async fn recall_past_half_the_deadline_keeps_context_and_original_prompt_observation() {
    // 1600ms of real HTTP work cannot fit the old <=1500ms work allowance.
    // A 3000ms hook reserves at most 200ms, leaving ~2800ms for work and
    // ~1200ms of startup/scheduling headroom beyond the delayed response.
    // Assert output and callback order, not a narrow elapsed-time measurement.
    assert_deadline_work(3000, Duration::from_millis(1600)).await;
}

async fn assert_deadline_work(timeout_ms: u64, delay: Duration) {
    let fixture = Fixture::start(delay).await;
    let output = run_hook(&fixture.url, timeout_ms).await;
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
    fixture.assert_original_prompt();
    let trace = fixture.trace.lock().expect("read fixture callback trace");
    assert_eq!(*trace, ["recall-request", "recall-response"]);
}

#[tokio::test]
async fn stalled_recall_fails_open_without_waiting_for_the_http_response() {
    let fixture = Fixture::start(Duration::from_secs(10)).await;
    let output = run_hook(&fixture.url, 3000).await;
    assert!(output.status.success(), "native hook must fail open");
    let rendered: Value =
        serde_json::from_slice(&output.stdout).expect("decode the fail-open native hook response");
    assert_eq!(rendered, json!({"context": ""}));
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(PROMPT),
        "deadline diagnostics must not disclose the prompt"
    );
    // Checking the received request rules out an early settings/startup failure.
    fixture.assert_original_prompt();
    let trace = fixture.trace.lock().expect("read stalled fixture trace");
    assert_eq!(*trace, ["recall-request"]);
    // run_hook's watchdog bounds the actual CLI parent exit, not just a task.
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

async fn run_hook(url: &str, timeout_ms: u64) -> Output {
    let dir = temp_dir("nm-native-deadline-");
    let settings = dir.path().join("harness.json");
    std::fs::write(
        &settings,
        serde_json::to_vec(&json!({
            "url": "http://127.0.0.1:1",
            "aclpUrl": url,
            "namespace": NAMESPACE,
            "timeoutMs": 8000
        }))
        .expect("serialize private native hook settings"),
    )
    .expect("write private native hook settings");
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
    sessions: Arc<Mutex<Vec<(String, String)>>>,
    trace: Arc<Mutex<Vec<&'static str>>>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn start(delay: Duration) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the private deadline ACLP fixture");
        let address = listener
            .local_addr()
            .expect("read the ACLP fixture address");
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let trace = Arc::new(Mutex::new(Vec::new()));
        let (seen, marks) = (Arc::clone(&sessions), Arc::clone(&trace));
        let schema = context_schema().expect("compile the context schema");
        let callbacks = Callbacks::new().request(&schema, move |params: InputSubmittedParams| {
            let (seen, marks) = (Arc::clone(&seen), Arc::clone(&marks));
            async move {
                seen.lock()
                    .expect("capture the ACLP request")
                    .push((params.session_id.clone(), prompt(&params)));
                marks
                    .lock()
                    .expect("record fixture order")
                    .push("recall-request");
                tokio::time::sleep(delay).await;
                marks
                    .lock()
                    .expect("record fixture order")
                    .push("recall-response");
                Ok::<_, std::convert::Infallible>(ContextReply {
                    context: vec![ContextItem {
                        id: "synthetic-memory".to_owned(),
                        content: MEMORY.to_owned(),
                    }],
                })
            }
        });
        let server =
            Server::new(callbacks, ServerOptions::new()).expect("configure the ACLP fixture");
        let task =
            tokio::spawn(server.serve(listener, tokio::time::sleep(Duration::from_secs(12))));
        Self {
            url: format!("http://{address}/aclp"),
            sessions,
            trace,
            task,
        }
    }

    fn assert_original_prompt(&self) {
        let sessions = self
            .sessions
            .lock()
            .expect("read synthetic fixture requests");
        assert_eq!(
            sessions.len(),
            1,
            "one recalling prompt is one ACLP request"
        );
        let (session, text) = &sessions[0];
        assert_eq!(text, PROMPT);
        assert!(
            session.starts_with("session-") && !session.contains("synthetic-native-session"),
            "the session identity is hashed, never the vendor id: {session}"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
