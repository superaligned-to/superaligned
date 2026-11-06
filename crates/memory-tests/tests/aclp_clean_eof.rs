#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use memory_tests::temp_dir;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

fn fixture() -> PathBuf {
    let exe = std::env::current_exe().expect("locate the regression test executable");
    let target = exe
        .parent()
        .and_then(|deps| deps.parent())
        .expect("find the Cargo target directory above the test executable");
    let path = target.join("examples").join(format!(
        "aclp_clean_eof_fixture{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        path.exists(),
        "{} is missing; run cargo build -p memory-tests --example aclp_clean_eof_fixture",
        path.display()
    );
    path
}

fn event(id: &str, sequence: u64, kind: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "events/notify",
        "params": {
            "connection_id": "c",
            "event": {
                "event_id": id,
                "session_id": "s",
                "sequence": sequence,
                "type": kind,
                "data": {},
                "truncations": []
            }
        }
    })
}

fn final_notifications() -> Vec<u8> {
    let mut bytes = Vec::new();
    for frame in [
        event("message-1", 1, "message.received"),
        event("message-2", 2, "message.received"),
        event("ended", 3, "session.ended"),
    ] {
        serde_json::to_writer(&mut bytes, &frame).expect("serialize a final notification");
        bytes.push(b'\n');
    }
    bytes
}

async fn run(final_bytes: &[u8]) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = temp_dir("nm-aclp-clean-eof-");
        let capture_path = dir.path().join("capture.json");
        let mut child = Command::new(fixture())
            .arg(&capture_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the ACLP clean EOF fixture");
        let pid = child
            .id()
            .expect("fixture process has a PID before waiting");
        let mut stdin = child.stdin.take().expect("take the fixture stdin pipe");
        let mut stdout = BufReader::new(child.stdout.take().expect("take the fixture stdout pipe"));
        let initialize = json!({
            "jsonrpc": "2.0", "id": "initialize", "method": "initialize",
            "params": {
                "versions": ["0.1"], "installation_id": "i", "connection_id": "c",
                "host": { "name": "clean-eof-test", "version": "1" },
                "capabilities": {
                    "boundaries": ["model.before_request"],
                    "profiles": ["events-v1"], "residency": "removable"
                },
                "grants": {
                    "events": ["message.received", "session.ended"],
                    "input_fields": [],
                    "scopes": [{ "kind": "project", "id": "p" }]
                },
                "limits": { "max_frame_bytes": 65536, "max_inflight_resolves": 2 }
            }
        });
        let mut line = serde_json::to_vec(&initialize).expect("serialize the initialize request");
        line.push(b'\n');
        stdin
            .write_all(&line)
            .await
            .expect("write the fixture initialize request");
        let mut response = String::new();
        assert!(
            stdout
                .read_line(&mut response)
                .await
                .expect("read the fixture initialize response")
                > 0
        );
        let response: Value =
            serde_json::from_str(&response).expect("decode the fixture initialize response");
        assert_eq!(response["id"], "initialize");
        assert_eq!(response["result"]["profiles"], json!(["events-v1"]));
        assert_eq!(response["result"]["version"], "0.1");

        stdin
            .write_all(final_bytes)
            .await
            .expect("write the fixture final input bytes");
        drop(stdin);
        let output = child
            .wait_with_output()
            .await
            .expect("wait for the fixture process exit");
        let capture: Value = serde_json::from_slice(
            &std::fs::read(&capture_path).expect("read the fixture handler capture"),
        )
        .expect("decode the fixture handler capture");
        assert_eq!(
            output.status.success(),
            capture["reason"] == "Eof",
            "unexpected fixture exit: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if capture["reason"] != "Eof" {
            assert!(!output.stderr.is_empty(), "fatal closure must be reported");
        }
        assert_eq!(capture["pid"], pid);
        capture
    })
    .await
    .expect("clean EOF fixture did not exit")
}

#[tokio::test]
async fn clean_eof_drains_decoded_final_notifications_in_session_order() {
    let capture = run(&final_notifications()).await;
    assert_eq!(capture["reason"], "Eof");
    assert_eq!(capture["code"], Value::Null);
    let events = capture["events"]
        .as_array()
        .expect("fixture capture contains an events array");
    assert_eq!(
        events.len(),
        3,
        "final notification handlers must all finish"
    );
    let ids: Vec<_> = events
        .iter()
        .map(|e| {
            e["event_id"]
                .as_str()
                .expect("captured event has a string ID")
        })
        .collect();
    assert_eq!(ids, ["message-1", "message-2", "ended"]);
    assert_eq!(events[2]["type"], "session.ended");
}

#[tokio::test]
async fn unterminated_final_frame_remains_fatal_without_dispatch() {
    let mut bytes = final_notifications();
    bytes.pop();
    let capture = run(&bytes).await;
    assert_eq!(capture["reason"], "ProtocolError");
    assert_eq!(capture["code"], "UnterminatedFrame");
    assert_eq!(capture["events"], json!([]));
}

#[tokio::test]
async fn invalid_json_after_decoded_notifications_remains_fatal_without_dispatch() {
    let mut bytes = final_notifications();
    bytes.extend_from_slice(b"x\n");
    let capture = run(&bytes).await;
    assert_eq!(capture["reason"], "ProtocolError");
    assert_eq!(capture["code"], "InvalidJson");
    assert_eq!(capture["events"], json!([]));
}

#[tokio::test]
async fn invalid_utf8_after_decoded_notifications_remains_fatal_without_dispatch() {
    let mut bytes = final_notifications();
    bytes.extend_from_slice(b"\xc0\xaf\n");
    let capture = run(&bytes).await;
    assert_eq!(capture["reason"], "ProtocolError");
    assert_eq!(capture["code"], "InvalidUtf8");
    assert_eq!(capture["events"], json!([]));
}

#[tokio::test]
async fn partial_json_after_decoded_notifications_remains_fatal_without_dispatch() {
    let mut bytes = final_notifications();
    bytes.extend_from_slice(b"{\"jsonrpc\":");
    let capture = run(&bytes).await;
    assert_eq!(capture["reason"], "ProtocolError");
    assert_eq!(capture["code"], "UnterminatedFrame");
    assert_eq!(capture["events"], json!([]));
}
