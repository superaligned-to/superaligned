use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::commands::test_http::{Stub, serve as serve_stub};
use crate::harness::credential::{Credential, credential_path_for, write_credential_file};
use crate::harness::settings::HarnessSettings;

use super::*;

type Check = Result<(), String>;

fn project(id: &str) -> Result<Scope, String> {
    Ok(Scope {
        kind: ScopeKind::Project,
        id: Id::new(id).map_err(|e| e.to_string())?,
    })
}

fn init_params() -> Value {
    json!({
        "versions": ["0.1"],
        "installation_id": "i1",
        "connection_id": "c1",
        "host": { "name": "test", "version": "1" },
        "capabilities": {
            "boundaries": ["model.before_request"],
            "profiles": ["auth-v1"],
            "residency": "removable"
        },
        "grants": {
            "events": [],
            "input_fields": ["current_task"],
            "scopes": [{ "kind": "project", "id": "p1" }]
        },
        "limits": { "max_frame_bytes": 4_194_304, "max_inflight_resolves": 8 }
    })
}

fn resolve_params(scope: &str, input: Value, max_items: u64) -> Value {
    json!({
        "connection_id": "c1",
        "session_id": "s1",
        "model_request_id": "m1",
        "boundary": "model.before_request",
        "generation": 0,
        "scope": { "kind": "project", "id": scope },
        "cause_event_ids": [],
        "input": input,
        "truncations": [],
        "budget": {
            "max_tokens": 1000,
            "max_items": max_items,
            "max_bytes": 32_768,
            "tokenizer": { "id": "t", "revision": "1" }
        },
        "timeout_ms": 250
    })
}

fn rpc(id: &str, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn settings(url: &str) -> HarnessSettings {
    HarnessSettings {
        url: Some(url.to_owned()),
        token: None,
        client_id: None,
        namespace: String::new(),
        timeout_ms: 1_000,
    }
}

struct Session {
    code: i32,
    replies: Vec<Value>,
    notes: Vec<Value>,
    stderr: String,
}

struct Plan {
    link: Link,
    metadata: Option<AuthMetadata>,
    poll_every: Duration,
    linger: Duration,
}

fn plan(settings: HarnessSettings) -> Result<Plan, String> {
    Ok(Plan {
        link: Link {
            settings,
            native_semantic_budget: false,
            auth: None,
            access: None,
            client: http_client().ok_or("no http client")?,
        },
        metadata: None,
        poll_every: Duration::from_secs(3600),
        linger: Duration::from_millis(100),
    })
}

async fn drive(p: Plan, frames: Vec<Value>) -> Result<Session, String> {
    let (mut host_out, srv_in) = tokio::io::duplex(1 << 20);
    let (srv_out, host_in) = tokio::io::duplex(1 << 20);
    let mut stderr: Vec<u8> = Vec::new();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let reader = tokio::spawn(async move {
        let mut lines = BufReader::new(host_in).lines();
        let mut all = Vec::new();
        while let Ok(Some(l)) = lines.next_line().await {
            let v: Value = serde_json::from_str(&l).map_err(|e| e.to_string())?;
            let _ = tx.send(v.clone());
            all.push(v);
        }
        Ok::<_, String>(all)
    });
    let linger = p.linger;
    let host = async move {
        for f in frames {
            let line = format!("{f}\n");
            if host_out.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let Some(id) = f.get("id").cloned() else {
                continue;
            };
            loop {
                match rx.recv().await {
                    Some(v) if v.get("id") == Some(&id) => break,
                    Some(_) => {}
                    None => return,
                }
            }
        }
        tokio::time::sleep(linger).await;
        drop(host_out);
    };
    let (code, ()) = tokio::join!(
        serve(
            p.link,
            p.metadata,
            p.poll_every,
            srv_in,
            srv_out,
            &mut stderr
        ),
        host
    );
    let all = reader.await.map_err(|e| e.to_string())??;
    let (replies, notes) = all.into_iter().partition(|v| v.get("id").is_some());
    Ok(Session {
        code,
        replies,
        notes,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

async fn exchange(
    metadata: Option<AuthMetadata>,
    frames: Vec<Value>,
) -> Result<(i32, Vec<Value>), String> {
    let mut p = plan(settings("http://127.0.0.1:9"))?;
    p.metadata = metadata;
    let s = drive(p, frames).await?;
    Ok((s.code, s.replies))
}

fn error_code(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v["error"]["code"].as_i64())
}

#[tokio::test]
async fn initialize_requires_a_common_version() -> Check {
    let mut params = init_params();
    params["versions"] = json!(["9.9"]);
    let (_, seen) = exchange(None, vec![rpc("i", "initialize", params)]).await?;
    assert_eq!(error_code(seen.first()), Some(-32001));
    Ok(())
}

#[tokio::test]
async fn initialize_returns_memory_identity_limits_and_profiles() -> Check {
    let (code, seen) = exchange(None, vec![rpc("i", "initialize", init_params())]).await?;
    let res = &seen.first().ok_or("no response")?["result"];
    assert_eq!(res["server"], json!({ "id": "memory", "name": "Memory" }));
    assert_eq!(
        res["limits"],
        json!({ "max_frame_bytes": 1_048_576, "max_inflight_resolves": 4 })
    );
    assert_eq!(res["profiles"], json!([]));
    assert!(res.get("accepted").is_none());
    assert_eq!(code, 0);
    Ok(())
}

#[tokio::test]
async fn initialize_with_auth_metadata_requires_the_host_token() -> Check {
    let base = url::Url::parse("http://127.0.0.1:8799").map_err(|e| e.to_string())?;
    let meta = auth_metadata(&base, None, None);
    let (_, seen) = exchange(meta, vec![rpc("i", "initialize", init_params())]).await?;
    let err = &seen.first().ok_or("no response")?["error"];
    assert_eq!(err["code"], json!(-32007));
    assert_eq!(err["data"]["kind"], json!("oauth2"));
    assert_eq!(err["data"]["resource"], json!("http://127.0.0.1:8799/mcp"));
    Ok(())
}

#[tokio::test]
async fn resolve_rejects_before_initialize() -> Check {
    let req = rpc("r", "context/resolve", resolve_params("p1", json!({}), 4));
    let (_, seen) = exchange(None, vec![req]).await?;
    assert_eq!(error_code(seen.first()), Some(-32002));
    Ok(())
}

#[tokio::test]
async fn resolve_denies_ungranted_scope_and_input_field() -> Check {
    let frames = vec![
        rpc("i", "initialize", init_params()),
        rpc(
            "scope",
            "context/resolve",
            resolve_params("other", json!({}), 4),
        ),
        rpc(
            "field",
            "context/resolve",
            resolve_params("p1", json!({ "tool_result": "x" }), 4),
        ),
        rpc("ok", "context/resolve", resolve_params("p1", json!({}), 4)),
    ];
    let (_, seen) = exchange(None, frames).await?;
    assert_eq!(error_code(seen.get(1)), Some(-32004));
    assert_eq!(error_code(seen.get(2)), Some(-32004));
    assert_eq!(
        seen.get(3).map(|v| &v["result"]),
        Some(&json!({ "items": [] }))
    );
    Ok(())
}

#[test]
fn query_passes_current_task_as_prompt() -> Check {
    let req: ResolveParams =
        serde_json::from_value(resolve_params("p1", json!({ "current_task": "parser" }), 4))
            .map_err(|e| e.to_string())?;
    assert_eq!(
        query(&req),
        Some(Query {
            prompt: "parser".to_owned(),
            max_items: 4,
            max_bytes: 32_768
        })
    );
    let empty: ResolveParams =
        serde_json::from_value(resolve_params("p1", json!({}), 4)).map_err(|e| e.to_string())?;
    assert_eq!(query(&empty), None);
    Ok(())
}

#[test]
fn items_respect_max_items_and_whole_item_bytes() -> Check {
    let scope = project("p1")?;
    let memories = vec![
        Memory {
            id: "a".into(),
            content: "x".repeat(40),
        },
        Memory {
            id: "b".into(),
            content: "y".repeat(40),
        },
    ];
    assert_eq!(build_items(&scope, &memories, 8, 10_000).len(), 2);
    let single = serde_json::to_vec(&build_items(&scope, &memories[..1], 8, 10_000))
        .map_err(|e| e.to_string())?
        .len();
    assert_eq!(build_items(&scope, &memories, 8, single).len(), 1);
    assert_eq!(build_items(&scope, &memories, 0, 10_000).len(), 0);
    Ok(())
}

#[test]
fn items_carry_project_scope() -> Check {
    let scope = project("p1")?;
    let memories = vec![Memory {
        id: "m1".into(),
        content: "Run the tests.".into(),
    }];
    let items = build_items(&scope, &memories, 4, 10_000);
    let item = items.first().ok_or("no item")?;
    assert_eq!(item.scope, scope);
    assert_eq!(item.source_refs, Some(Vec::new()));
    Ok(())
}

#[test]
fn auth_requirement_uses_discovered_grant_types() -> Check {
    let base = url::Url::parse("http://127.0.0.1:8799").map_err(|e| e.to_string())?;
    let prm = JsonValue::from_json_str(
        r#"{"resource":"http://127.0.0.1:8799/mcp","authorization_servers":["http://127.0.0.1:8799"],"scopes_supported":["memory"]}"#,
    )
    .map_err(|e| e.to_string())?;
    let metadata = JsonValue::from_json_str(
        r#"{"grant_types_supported":["authorization_code","refresh_token","client_credentials","urn:ietf:params:oauth:grant-type:device_code"]}"#,
    )
    .map_err(|e| e.to_string())?;
    let data = serde_json::to_value(auth_metadata(&base, Some(&prm), Some(&metadata)))
        .map_err(|e| e.to_string())?;
    assert_eq!(
        data,
        json!({
            "kind": "oauth2",
            "resource": "http://127.0.0.1:8799/mcp",
            "authorization_server": "http://127.0.0.1:8799",
            "scopes": ["memory"],
            "grant_types": [
                "authorization_code",
                "urn:ietf:params:oauth:grant-type:device_code",
                "client_credentials"
            ]
        })
    );
    Ok(())
}

#[test]
fn auth_requirement_falls_back_without_the_documents() -> Check {
    let base = url::Url::parse("https://memory.example.com/").map_err(|e| e.to_string())?;
    let data = serde_json::to_value(auth_metadata(&base, None, None)).map_err(|e| e.to_string())?;
    assert_eq!(
        data,
        json!({
            "kind": "oauth2",
            "resource": "https://memory.example.com/mcp",
            "authorization_server": "https://memory.example.com",
            "scopes": ["memory"],
            "grant_types": ["authorization_code"]
        })
    );
    Ok(())
}

#[test]
fn auth_requirement_needs_a_valid_authorization_server() -> Check {
    let base = url::Url::parse("http://memory.example.com/").map_err(|e| e.to_string())?;
    assert_eq!(auth_metadata(&base, None, None), None);
    Ok(())
}

#[test]
fn parses_recall_and_get_many_payloads() -> Check {
    let recalled = r#"{"includedMemories":[{"id":"m2","locator":"x"},{"id":"m1","locator":"y"}]}"#;
    assert_eq!(
        parse_included(recalled),
        vec!["m2".to_string(), "m1".to_string()]
    );
    let fetched = r#"{"memories":[{"id":"m1","content":"Run the tests."}],"missing":[]}"#;
    assert_eq!(
        parse_memories(fetched),
        vec![Memory {
            id: "m1".into(),
            content: "Run the tests.".into()
        }]
    );
    Ok(())
}

fn init_with(profiles: &[&str]) -> Value {
    let mut p = init_params();
    p["capabilities"]["profiles"] = json!(profiles);
    p["grants"] = json!({
        "events": ["message.received", "tool.started", "tool.completed", "session.ended"],
        "input_fields": ["current_task", "message_text", "tool_name", "tool_arguments"],
        "scopes": [
            { "kind": "project", "id": "p1" },
            { "kind": "project", "id": "abc123" },
            { "kind": "session", "id": "s1" }
        ]
    });
    p
}

fn event(seq: u64, kind: &str, data: Value, call: Option<&str>) -> Value {
    let mut ev = json!({
        "event_id": format!("e{seq}"),
        "session_id": "s1",
        "sequence": seq,
        "type": kind,
        "data": data,
        "truncations": []
    });
    if let Some(c) = call {
        ev["tool_call_id"] = json!(c);
    }
    json!({
        "jsonrpc": "2.0",
        "method": "events/notify",
        "params": { "connection_id": "c1", "event": ev }
    })
}

fn tool_done(seq: u64, name: &str, args: Value) -> Value {
    event(
        seq,
        "tool.completed",
        json!({ "tool_name": name, "tool_arguments": args, "outcome": "success" }),
        Some(&format!("call{seq}")),
    )
}

fn said(seq: u64, msg: &str) -> Value {
    event(
        seq,
        "message.received",
        json!({ "message_text": msg }),
        None,
    )
}

fn resolve(id: &str, scope: &str) -> Value {
    rpc(
        id,
        "context/resolve",
        resolve_params(scope, json!({ "current_task": "parser" }), 4),
    )
}

fn mcp_reply(payload: &Value) -> (u16, String) {
    (
        200,
        json!({
            "jsonrpc": "2.0",
            "id": "aclp",
            "result": { "content": [{ "type": "text", "text": payload.to_string() }] }
        })
        .to_string(),
    )
}

fn body_of(req: &str) -> Value {
    req.split_once("\r\n\r\n")
        .and_then(|(_, b)| serde_json::from_str(b).ok())
        .unwrap_or(Value::Null)
}

fn path_of(req: &str) -> String {
    req.split_whitespace().nth(1).unwrap_or_default().to_owned()
}

fn calls(stub: &Stub, tool: &str) -> Vec<Value> {
    stub.requests()
        .iter()
        .filter(|r| path_of(r) == "/mcp")
        .map(|r| body_of(r))
        .filter(|b| b["params"]["name"] == json!(tool))
        .map(|b| b["params"]["arguments"].clone())
        .collect()
}

fn memories() -> Value {
    json!({ "memories": [
        { "id": "mem-a", "content": "A" },
        { "id": "mem-b", "content": "B" }
    ], "missing": [] })
}

async fn upstream(gone_after_first: bool) -> Stub {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    serve_stub(move |req: &str| {
        let b = body_of(req);
        match b["params"]["name"].as_str() {
            Some("recall_run") => mcp_reply(&json!({
                "includedMemories": [{ "id": "mem-a" }, { "id": "mem-b" }]
            })),
            Some("memory_get_many") => {
                let seen = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if gone_after_first && seen > 0 {
                    mcp_reply(&json!({
                        "memories": [{ "id": "mem-b", "content": "B" }],
                        "missing": ["mem-a"]
                    }))
                } else {
                    mcp_reply(&memories())
                }
            }
            _ => mcp_reply(&json!({ "extracted": 0 })),
        }
    })
    .await
}

#[tokio::test]
async fn initialize_offers_events_and_changes() -> Check {
    let (_, seen) = exchange(
        None,
        vec![rpc(
            "i",
            "initialize",
            init_with(&["events-v1", "changes-v1"]),
        )],
    )
    .await?;
    let res = &seen.first().ok_or("no response")?["result"];
    assert_eq!(res["profiles"], json!(["events-v1", "changes-v1"]));
    Ok(())
}

#[tokio::test]
async fn a_mutating_tool_completion_is_observed_once() -> Check {
    let stub = upstream(false).await;
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        tool_done(1, "Write", json!({ "file_path": "a" })),
    ];
    let s = drive(plan(settings(&stub.url))?, frames).await?;
    assert_eq!(s.code, 0);
    assert_eq!(
        calls(&stub, "turn_observe"),
        vec![json!({
            "sessionKey": "s1",
            "role": "assistant",
            "content": "tool: Write\nfile_path: a\nstatus: success",
            "harnessEvent": "tool.completed"
        })]
    );
    Ok(())
}

#[tokio::test]
async fn read_only_tools_are_not_observed() -> Check {
    let stub = upstream(false).await;
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        event(
            1,
            "tool.started",
            json!({ "tool_name": "mcp__endurance__ticket_get", "tool_arguments": { "id": "END-1" } }),
            Some("c1"),
        ),
        tool_done(2, "mcp__endurance__ticket_get", json!({ "id": "END-1" })),
        tool_done(3, "Read", json!({ "file_path": "/x/lib.rs" })),
    ];
    let s = drive(plan(settings(&stub.url))?, frames).await?;
    assert_eq!(s.code, 0);
    assert!(calls(&stub, "turn_observe").is_empty());
    assert!(stub.requests().iter().all(|r| !r.contains("tool_result")));
    assert!(stub.requests().iter().all(|r| !r.contains("END-1")));
    Ok(())
}

#[tokio::test]
async fn events_before_any_resolve_carry_the_host_token() -> Check {
    let stub = upstream(false).await;
    let base = url::Url::parse(&stub.url).map_err(|e| e.to_string())?;
    let mut p = plan(settings(&stub.url))?;
    p.metadata = auth_metadata(&base, None, None);
    let mut init = init_with(&["events-v1", "auth-v1"]);
    init["auth"] = json!({ "token_type": "Bearer", "access_token": "host-tok" });
    let frames = vec![rpc("i", "initialize", init), said(1, "first")];
    let s = drive(p, frames).await?;
    assert_eq!(s.code, 0, "{}", s.stderr);
    let observed: Vec<String> = stub
        .requests()
        .into_iter()
        .filter(|r| path_of(r) == "/mcp")
        .collect();
    assert_eq!(observed.len(), 1, "{}", s.stderr);
    assert!(
        observed[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer host-tok")
    );
    Ok(())
}

#[tokio::test]
async fn events_forward_in_order_and_only_session_end_flushes() -> Check {
    let stub = upstream(false).await;
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        said(1, "one"),
        said(2, "two"),
        tool_done(3, "Edit", json!({ "file_path": "b.rs" })),
    ];
    drive(plan(settings(&stub.url))?, frames).await?;
    let got = calls(&stub, "turn_observe");
    let contents: Vec<&Value> = got.iter().map(|c| &c["content"]).collect();
    assert_eq!(
        contents,
        vec![
            &json!("one"),
            &json!("two"),
            &json!("tool: Edit\nfile_path: b.rs\nstatus: success")
        ]
    );
    assert!(got.iter().all(|c| c.get("flush").is_none()));

    let stub = upstream(false).await;
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        said(1, "bye"),
        event(2, "session.ended", json!({}), None),
    ];
    drive(plan(settings(&stub.url))?, frames).await?;
    let got = calls(&stub, "turn_observe");
    assert_eq!(got.len(), 2);
    assert_eq!(
        got[1],
        json!({
            "sessionKey": "s1",
            "role": "assistant",
            "content": "",
            "harnessEvent": "session.ended",
            "flush": true
        })
    );
    Ok(())
}

async fn upstream_observe_fails(status: u16, delay: Duration) -> Stub {
    serve_stub(move |req: &str| {
        let b = body_of(req);
        match b["params"]["name"].as_str() {
            Some("recall_run") => mcp_reply(&json!({ "includedMemories": [] })),
            _ => {
                std::thread::sleep(delay);
                (status, "{}".to_owned())
            }
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_or_failing_upstream_never_fences_the_connection() -> Check {
    for (status, delay) in [(200, Duration::from_secs(2)), (500, Duration::ZERO)] {
        let stub = upstream_observe_fails(status, delay).await;
        let mut frames = vec![rpc("i", "initialize", init_with(&["events-v1"]))];
        frames.extend((1..=40).map(|i| said(i, "x")));
        frames.push(resolve("r", "p1"));
        let s = drive(plan(settings(&stub.url))?, frames).await?;
        assert_eq!(s.code, 0, "{}", s.stderr);
        let reply = s.replies.last().ok_or("no reply")?;
        assert_eq!(reply["id"], json!("r"));
        assert_eq!(reply["result"], json!({ "items": [] }), "{}", s.stderr);
    }
    Ok(())
}

#[tokio::test]
async fn resolve_uses_generic_project_scope_and_settings_namespace_without_tier_header() -> Check {
    let stub = upstream(false).await;
    let mut cfg = settings(&stub.url);
    cfg.namespace = "default".to_owned();
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        resolve("r", "abc123"),
    ];
    let session = drive(plan(cfg)?, frames).await?;
    let items = &session.replies.last().ok_or("no reply")?["result"]["items"];
    assert_eq!(items.as_array().map(Vec::len), Some(2));
    assert_eq!(
        calls(&stub, "recall_run"),
        vec![json!({
            "prompt": "parser",
            "limit": 4,
            "sessionKey": "s1",
            "harnessEvent": "context.resolve",
            "namespace": "default"
        })]
    );
    assert!(
        stub.requests()
            .iter()
            .all(|request| !request.to_ascii_lowercase().contains("x-memory-scope:"))
    );
    Ok(())
}

async fn changes_session(profiles: &[&str]) -> Result<(Stub, Session), String> {
    let stub = upstream(true).await;
    let mut p = plan(settings(&stub.url))?;
    p.poll_every = Duration::from_millis(40);
    p.linger = Duration::from_millis(600);
    let frames = vec![
        rpc("i", "initialize", init_with(profiles)),
        resolve("r", "p1"),
    ];
    let s = drive(p, frames).await?;
    Ok((stub, s))
}

#[tokio::test]
async fn a_served_memory_that_goes_stale_is_invalidated_once() -> Check {
    let (stub, s) = changes_session(&["events-v1", "changes-v1"]).await?;
    let changed: Vec<&Value> = s
        .notes
        .iter()
        .filter(|n| n["method"] == json!("context/changed"))
        .collect();
    assert_eq!(changed.len(), 1, "{:?}", s.notes);
    assert_eq!(changed[0]["params"]["session_id"], json!("s1"));
    assert_eq!(changed[0]["params"]["invalidated"], json!(["mem-a"]));
    assert!(calls(&stub, "memory_get_many").len() >= 3);
    Ok(())
}

#[tokio::test]
async fn a_host_without_changes_gets_no_frame_and_no_poll() -> Check {
    let (stub, s) = changes_session(&["events-v1"]).await?;
    assert!(s.notes.is_empty(), "{:?}", s.notes);
    assert_eq!(calls(&stub, "memory_get_many").len(), 1);
    Ok(())
}

#[tokio::test]
async fn receipts_are_accepted_silently() -> Check {
    let stub = upstream(false).await;
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        resolve("r", "p1"),
        json!({
            "jsonrpc": "2.0",
            "method": "context/receipt",
            "params": {
                "receipt_id": "rc1",
                "connection_id": "c1",
                "session_id": "s1",
                "model_request_id": "m1",
                "resolve_request_id": "r",
                "outcome": "unknown",
                "items": []
            }
        }),
    ];
    let s = drive(plan(settings(&stub.url))?, frames).await?;
    assert_eq!(s.code, 0);
    assert!(s.stderr.is_empty(), "{}", s.stderr);
    Ok(())
}

#[tokio::test]
async fn an_expired_token_is_renewed_once_on_401() -> Check {
    let stub = serve_stub(|req: &str| {
        if path_of(req) == "/oauth/token" {
            return (
                200,
                json!({ "access_token": "fresh", "expires_in": 3600, "refresh_token": "r2" })
                    .to_string(),
            );
        }
        if !req.contains("Bearer fresh") {
            return (401, "{}".to_owned());
        }
        match body_of(req)["params"]["name"].as_str() {
            Some("recall_run") => mcp_reply(&json!({ "includedMemories": [{ "id": "mem-a" }] })),
            _ => mcp_reply(&memories()),
        }
    })
    .await;
    let dir = std::env::temp_dir().join(format!(
        "memory-aclp-renew-{}-{}",
        std::process::id(),
        now_iso().replace([':', '.'], "")
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let sf = dir.join("harness.json").display().to_string();
    let mut cred = Credential::new(&stub.url, "cli-1");
    cred.set("accessToken", JsonValue::from("stale"));
    cred.set("accessExpiresAtMs", JsonValue::Number(1.0));
    cred.set("refreshToken", JsonValue::from("r1"));
    write_credential_file(&credential_path_for(&sf), &cred).map_err(|e| e.to_string())?;
    let mut p = plan(settings(&stub.url))?;
    p.link.auth = Some("Bearer stale".to_owned());
    p.link.access = Some(AccessRequest {
        url: stub.url.clone(),
        client_id: Some("cli-1".to_owned()),
        legacy_token: None,
        settings_file: sf,
        timeout_ms: Some(1_000),
        now_ms: None,
    });
    let frames = vec![
        rpc("i", "initialize", init_with(&["events-v1"])),
        resolve("r", "p1"),
    ];
    let s = drive(p, frames).await?;
    let _ = std::fs::remove_dir_all(&dir);
    let items = &s.replies.last().ok_or("no reply")?["result"]["items"];
    assert_eq!(items.as_array().map(Vec::len), Some(2), "{}", s.stderr);
    let renewals = stub
        .requests()
        .iter()
        .filter(|r| path_of(r) == "/oauth/token")
        .count();
    assert_eq!(renewals, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_token_refresh_does_not_block_the_host_token() -> Check {
    let stub = serve_stub(|req: &str| {
        if path_of(req) == "/oauth/token" {
            std::thread::sleep(Duration::from_secs(2));
            return (
                200,
                json!({ "access_token": "fresh", "expires_in": 3600 }).to_string(),
            );
        }
        (401, "{}".to_owned())
    })
    .await;
    let dir = std::env::temp_dir().join(format!(
        "memory-aclp-slow-renew-{}-{}",
        std::process::id(),
        now_iso().replace([':', '.'], "")
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let sf = dir.join("harness.json").display().to_string();
    let mut cred = Credential::new(&stub.url, "cli-1");
    cred.set("accessToken", JsonValue::from("stale"));
    cred.set("accessExpiresAtMs", JsonValue::Number(1.0));
    cred.set("refreshToken", JsonValue::from("r1"));
    write_credential_file(&credential_path_for(&sf), &cred).map_err(|e| e.to_string())?;
    let mut p = plan(settings(&stub.url))?;
    p.link.auth = Some("Bearer stale".to_owned());
    p.link.access = Some(AccessRequest {
        url: stub.url.clone(),
        client_id: Some("cli-1".to_owned()),
        legacy_token: None,
        settings_file: sf,
        timeout_ms: Some(5_000),
        now_ms: None,
    });
    let (log, _logs) = mpsc::unbounded_channel::<String>();
    let up = Arc::new(Upstream::new(p.link, log));
    let bg = Arc::clone(&up);
    let job = tokio::spawn(async move {
        let _ = bg.post("/mcp", "{}", None, Duration::from_secs(5)).await;
    });
    let start = std::time::Instant::now();
    while stub.requests().is_empty() {
        if start.elapsed() > Duration::from_secs(1) {
            return Err("no upstream call".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    let t = std::time::Instant::now();
    up.remember_host(Some("host-tok")).await;
    let waited = t.elapsed();
    let _ = job.await;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(waited < Duration::from_millis(500), "waited {waited:?}");
    Ok(())
}
