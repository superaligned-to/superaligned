#![recursion_limit = "256"]

use std::path::Path;
use std::time::Duration;

use aclp::events::{
    ContentBlock, InputSubmittedParams, ObservedToolCall, SessionEndedParams, ToolCompletion,
    ToolFinishedParams, WorkspaceChange, WorkspaceChangedParams, WorkspaceRef,
};
use aclp::{Client, ClientError, ClientOptions, DiscoverOptions, discover};
use bfm_core::compat::Env;
use bfm_server::aclp::context_schema;
use bfm_server::boot::{BootOpts, Booted, boot, runtime};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::Value;
use serde_json::json;

const MEMORY: &str = "The amber renderer deploys behind the copper gateway.";

async fn tool(port: u16, name: &str, args: Value) -> Value {
    let host = format!("127.0.0.1:{port}");
    let rpc = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let spec = json!({
        "method": "POST",
        "target": "/mcp",
        "headers": [["Host", "{host}"], ["Content-Type", "application/json"]],
        "body": rpc.to_string(),
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let body: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{body}"));
    serde_json::from_str(text).unwrap_or(Value::Null)
}

async fn start(dir: &Path, settings: Option<Value>) -> Booted {
    let raw = serde_json::from_str::<Value>(
        &json!({
            "data_dir": dir.to_string_lossy(),
            "storage_driver": "postgres",
            "database_url": bfm_store::testing::url_at(dir),
            "embedding_driver": "none",
            "listen_address": "127.0.0.1",
        })
        .to_string(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let cfg =
        parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|error| panic!("{error:?}"));
    if let Some(settings) = settings {
        bfm_store::registry::write_state_file(
            &dir.join("state").join("settings.json"),
            &settings.to_string(),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    }
    boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"))
}

fn schema() -> aclp::ResultSchema<bfm_server::aclp::ContextReply> {
    context_schema().unwrap_or_else(|error| panic!("{error}"))
}

fn client(live: &Booted) -> Client {
    let url = format!("http://127.0.0.1:{}/aclp", live.aclp_addr.port());
    Client::new(ClientOptions::new(url)).unwrap_or_else(|error| panic!("{error}"))
}

fn input(text: &str) -> InputSubmittedParams {
    InputSubmittedParams {
        session_id: "aclp-session".to_owned(),
        run_id: None,
        agent_id: None,
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        structured_content: None,
    }
}

fn tool_call(name: &str, outcome: ToolCompletion) -> ToolFinishedParams {
    ToolFinishedParams {
        session_id: "aclp-session".to_owned(),
        run_id: None,
        agent_id: None,
        call: ObservedToolCall {
            id: Some("call-1".to_owned()),
            name: name.to_owned(),
            arguments: Some(json!({"file_path": "src/gateway.rs", "content": "private body"})),
        },
        outcome,
    }
}

async fn observed(dir: &Path, want: impl Fn(&str) -> bool) -> bool {
    for _ in 0..100 {
        let queue = bfm_service::ingest_log::read_log(dir, "default", usize::MAX)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        if queue
            .iter()
            .any(|e| e.stage == "observed" && e.text.as_deref().is_some_and(&want))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[test]
fn prompts_recall_context_and_events_are_captured_over_aclp() {
    runtime()
        .unwrap_or_else(|error| panic!("{error}"))
        .block_on(async {
            let dir = temp_dir("memory-aclp-endpoint-");
            let live = start(dir.path(), None).await;
            tool(
                live.port(),
                "memory_write",
                json!({"content": MEMORY, "category": "fact"}),
            )
            .await;
            let client = client(&live);

            let reply = client
                .request(&input("Where does the amber renderer deploy?"), &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(
                reply
                    .context
                    .iter()
                    .any(|item| item.content == MEMORY && !item.id.is_empty()),
                "{reply:?}"
            );
            assert!(observed(dir.path(), |t| t == "Where does the amber renderer deploy?").await);

            let empty = client
                .request(&input("   "), &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(empty.context.is_empty());

            client
                .notify(&input("Capture only, no recall."))
                .unwrap_or_else(|error| panic!("{error}"));
            client
                .notify(&tool_call(
                    "Write",
                    ToolCompletion::Succeeded { output: None },
                ))
                .unwrap_or_else(|error| panic!("{error}"));
            client
                .notify(&tool_call(
                    "Read",
                    ToolCompletion::Succeeded { output: None },
                ))
                .unwrap_or_else(|error| panic!("{error}"));
            client
                .notify(&SessionEndedParams {
                    session_id: "aclp-session".to_owned(),
                    run_id: None,
                    agent_id: None,
                    reason: None,
                })
                .unwrap_or_else(|error| panic!("{error}"));
            client
                .flush()
                .await
                .unwrap_or_else(|error| panic!("{error}"));

            assert!(observed(dir.path(), |t| t == "Capture only, no recall.").await);
            assert!(
                observed(dir.path(), |t| {
                    t == "tool: Write\nfile_path: src/gateway.rs\nstatus: success"
                })
                .await
            );
            let queue = bfm_service::ingest_log::read_log(dir.path(), "default", usize::MAX)
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(
                !queue
                    .iter()
                    .any(|e| e.text.as_deref().is_some_and(|t| t.contains("tool: Read")))
            );
            assert!(!queue.iter().any(|e| {
                e.text
                    .as_deref()
                    .is_some_and(|t| t.contains("private body"))
            }));
            live.stop().await;
        });
}

#[test]
fn observe_policy_disables_recall_and_unsupported_calls_fail_closed() {
    runtime()
        .unwrap_or_else(|error| panic!("{error}"))
        .block_on(async {
            let dir = temp_dir("memory-aclp-policy-");
            let policy =
                json!({"agent_overrides": {"local": {"observeEvents": ["message.received"]}}});
            let live = start(dir.path(), Some(policy)).await;
            tool(
                live.port(),
                "memory_write",
                json!({"content": MEMORY, "category": "fact"}),
            )
            .await;
            let client = client(&live);

            let reply = client
                .request(&input("Where does the amber renderer deploy?"), &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(
                reply.context.is_empty(),
                "context.resolve is not observed: {reply:?}"
            );

            let unsupported = client
                .request(
                    &tool_call("Write", ToolCompletion::Succeeded { output: None }),
                    &schema(),
                )
                .await;
            assert!(
                matches!(unsupported, Err(ClientError::Callback { code: -32601, .. })),
                "{unsupported:?}"
            );
            live.stop().await;
        });
}

#[test]
fn a_follow_up_recalls_from_the_last_prompt_and_the_workspace_is_accepted() {
    runtime()
        .unwrap_or_else(|error| panic!("{error}"))
        .block_on(async {
            let dir = temp_dir("memory-aclp-follow-up-");
            let live = start(dir.path(), None).await;
            tool(
                live.port(),
                "memory_write",
                json!({"content": MEMORY, "category": "fact"}),
            )
            .await;
            let client = client(&live);
            let has = |reply: &bfm_server::aclp::ContextReply| {
                reply.context.iter().any(|item| item.content == MEMORY)
            };

            let cold = client
                .request(&input("keep going"), &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(!has(&cold), "{cold:?}");

            client
                .notify(&WorkspaceChangedParams {
                    session_id: Some("aclp-session".to_owned()),
                    run_id: None,
                    agent_id: None,
                    workspace: WorkspaceRef {
                        uri: "file:///w/amber".to_owned(),
                        name: Some("amber".to_owned()),
                    },
                    change: WorkspaceChange::Opened,
                })
                .unwrap_or_else(|error| panic!("{error}"));
            client
                .flush()
                .await
                .unwrap_or_else(|error| panic!("{error}"));

            let mut asked = input("Where does the amber renderer deploy?");
            asked.structured_content = Some(json!({
                "cwd": "/w/amber", "root": "/w/amber", "repo": "amber",
                "branch": "main", "date": "2026-11-10"
            }));
            let first = client
                .request(&asked, &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(has(&first), "{first:?}");

            let follow = client
                .request(&input("keep going"), &schema())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(has(&follow), "{follow:?}");
            live.stop().await;
        });
}

#[test]
fn discovery_advertises_the_endpoint_its_events_and_input_submitted_as_a_request() {
    runtime()
        .unwrap_or_else(|error| panic!("{error}"))
        .block_on(async {
            let dir = temp_dir("memory-aclp-discovery-");
            let live = start(dir.path(), None).await;
            let url = format!("http://127.0.0.1:{}/aclp", live.aclp_addr.port());
            let doc = discover(&url, DiscoverOptions::new())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(doc.endpoint, url);
            assert_eq!(doc.name.as_deref(), Some("bfm"));
            assert!(doc.auth.methods.is_empty(), "{doc:?}");
            assert_eq!(
                doc.events,
                [
                    "input.submitted",
                    "model.finished",
                    "session.ended",
                    "session.started",
                    "tool.finished",
                    "workspace.changed"
                ]
            );
            assert_eq!(doc.requests, ["input.submitted"]);
            live.stop().await;
        });
}

struct NoTools;

impl bfm_server::Backend for NoTools {
    fn refresh(&self) -> bfm_server::Fut<'_, Result<(), bfm_server::Fail>> {
        Box::pin(async { Ok(()) })
    }

    fn routes(&self) -> &[&str] {
        &[]
    }

    fn call<'a>(
        &'a self,
        _call: &'a bfm_server::Call<'a>,
    ) -> bfm_server::Fut<'a, Result<bfm_server::Out, bfm_server::Fail>> {
        Box::pin(async { Err(bfm_server::Fail::other("unused")) })
    }

    fn mcp<'a>(
        &'a self,
        _call: &'a bfm_server::McpCall<'a>,
    ) -> bfm_server::Fut<'a, Result<Value, bfm_server::Fail>> {
        Box::pin(async { Err(bfm_server::Fail::other("unused")) })
    }
}

#[tokio::test]
async fn a_required_authorization_refuses_callers_without_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let url = format!(
        "http://{}/aclp",
        listener
            .local_addr()
            .unwrap_or_else(|error| panic!("{error}"))
    );
    let grant = bfm_server::Grant {
        token_id: "local".to_owned(),
        read_namespaces: vec!["default".to_owned()],
        write_namespace: "default".to_owned(),
        capabilities: bfm_core::access::Capabilities { admin: true },
        agent: None,
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(bfm_server::aclp::serve(
        listener,
        std::sync::Arc::new(NoTools),
        grant,
        Some("Bearer s3".to_owned()),
        async move {
            let _ = stopped.await;
        },
    ));
    let open =
        Client::new(ClientOptions::new(url.clone())).unwrap_or_else(|error| panic!("{error}"));
    assert!(open.request(&input("   "), &schema()).await.is_err());
    let held = Client::new(ClientOptions::new(url).authorization("Bearer s3"))
        .unwrap_or_else(|error| panic!("{error}"));
    let reply = held
        .request(&input("   "), &schema())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(reply.context.is_empty());
    assert!(stop.send(()).is_ok());
    let _ = task.await;
}
