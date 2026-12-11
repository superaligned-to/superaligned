use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aclp_hooks::{
    DispatchOptions, HarnessScope, HookEnv, OnError, RunOptions, ServerAuth, ServerEntry,
    add_server, run_hook,
};
use serde_json::Value;

#[expect(
    dead_code,
    reason = "shared scenario helpers are selectively used across integration test crates"
)]
mod scenarios;

use scenarios::scenarios_for_all_24;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-failed-{prefix}-{}-{id}", std::process::id()));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("failed creating temp dir: {err}");
        }
        Self(dir)
    }

    fn env(&self) -> HookEnv {
        let home = self.0.join("home");
        let cwd = home.join("repos").join("orbit");
        if let Err(err) = fs::create_dir_all(&cwd) {
            panic!("failed creating cwd: {err}");
        }
        HookEnv::with_paths(home, cwd)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_file(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => panic!("read {} failed: {err}", path.display()),
    }
}

async fn serve_broken(mode: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|err| panic!("bind failed: {err}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|err| panic!("local_addr failed: {err}"));
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            if mode == "http500" {
                let mut buf = [0u8; 8192];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
                let reply = "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, reply.as_bytes()).await;
            } else {
                held.push(socket);
            }
        }
    });
    format!("http://{addr}/aclp")
}

#[tokio::test]
async fn failed_servers_never_block_prompts_in_any_adapter() {
    let cwd = "/Users/alice/repos/orbit";
    let scenarios = scenarios_for_all_24(cwd);
    let endpoints = [
        ("refused", "http://127.0.0.1:9/aclp".to_owned()),
        ("http500", serve_broken("http500").await),
        ("timeout", serve_broken("timeout").await),
    ];

    for (mode, endpoint) in &endpoints {
        let tmp = TempDir::new(mode);
        let env = tmp.env();
        if let Err(err) = add_server(
            &env,
            ServerEntry {
                name: "broken".to_owned(),
                endpoint: endpoint.clone(),
                harnesses: HarnessScope::All,
                events: vec!["input.submitted".to_owned()],
                requests: vec!["input.submitted".to_owned()],
                auth: ServerAuth::None,
                on_error: None,
            },
        ) {
            panic!("add_server failed: {err}");
        }

        for sc in &scenarios {
            let Some((event, payload, _)) = &sc.prompt else {
                continue;
            };
            let out = run_hook(
                sc.harness.as_str(),
                event,
                &payload.to_string(),
                RunOptions {
                    env: Some(env.clone()),
                    dispatch: DispatchOptions {
                        request_timeout_ms: Some(300),
                        ..DispatchOptions::default()
                    },
                },
            )
            .await;

            assert_eq!(
                out.exit_code, 0,
                "{} {mode} must let the prompt through",
                sc.harness
            );
            assert!(
                !out.stderr
                    .as_deref()
                    .unwrap_or_default()
                    .contains("blocked"),
                "{} {mode} must not report a block",
                sc.harness
            );
        }

        let log = read_file(&env.hook_log_path());
        let lines: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|err| panic!("bad log line: {err}")))
            .collect();
        assert!(!lines.is_empty(), "{mode} wrote no log lines");
        assert!(
            lines
                .iter()
                .all(|l| l["outcome"] == "failed" && l["server"] == "broken")
        );
        assert!(
            !log.contains("How is Orbit deployed?"),
            "{mode} log leaked prompt text"
        );
    }
}

#[tokio::test]
async fn explicit_on_error_deny_still_blocks_prompts() {
    let tmp = TempDir::new("deny-opt-in");
    let env = tmp.env();
    if let Err(err) = add_server(
        &env,
        ServerEntry {
            name: "strict".to_owned(),
            endpoint: "http://127.0.0.1:9/aclp".to_owned(),
            harnesses: HarnessScope::All,
            events: vec!["input.submitted".to_owned()],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: Some(OnError::Deny),
        },
    ) {
        panic!("add_server failed: {err}");
    }
    let payload = serde_json::json!({ "session_id": "s1", "cwd": "/tmp", "prompt": "hi" });

    let out = run_hook(
        "claude-code",
        "UserPromptSubmit",
        &payload.to_string(),
        RunOptions {
            env: Some(env),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(300),
                ..DispatchOptions::default()
            },
        },
    )
    .await;

    assert_eq!(out.exit_code, 2);
}
