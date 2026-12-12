#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("worker-writes-");
    extra["database_url"] = Value::String(dir.database_url());
    extra["listen_address"] = json!("127.0.0.1");
    let cfg = parse_config(&extra, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

async fn req_with_headers(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> (u16, Value, Parsed) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    for (k, v) in extra_headers {
        headers.push(json!([*k, *v]));
    }
    let mut spec = json!({"method": method, "target": target});
    if let Some(b) = body {
        headers.push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    spec["headers"] = Value::Array(headers);
    let parsed = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let val = serde_json::from_str(&parsed.body).unwrap_or(Value::Null);
    (parsed.status, val, parsed)
}

async fn req(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (u16, Value) {
    let (status, val, _) = req_with_headers(port, method, target, body, token, &[]).await;
    (status, val)
}

#[tokio::test]
async fn a_worker_writes_turns_sources_and_aliases_through_apply() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (status, applied) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "t0", "type": "turn", "properties": {
                    "session": "sess-1", "role": "user", "at": "2026-06-02T00:00:00.000Z",
                    "content": "which cache runs in production?"}},
                {"op": "add_node", "ref_id": "t1", "type": "turn", "properties": {
                    "session": "sess-1", "role": "assistant", "at": "2026-06-02T00:00:01.000Z",
                    "content": "the zeppelin cache runs on a Redis cluster"}},
                {"op": "write", "ref_id": "m", "content": "The zeppelin cache uses a Redis cluster in production.",
                    "category": "fact", "entity_ref": "auth_svc", "session_key": "sess-1"},
                {"op": "add_edge", "type": "source", "from": "m", "to": "t1"},
                {"op": "add_node", "type": "alias", "properties": {
                    "from": "auth_svc", "to": "service:auth", "verdict": "same",
                    "at": "2026-06-02T00:00:00.000Z"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{applied:?}");
    let mem_id = applied["results"][2]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("memory id: {applied}"))
        .to_owned();

    let (status, rec) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "zeppelin cache"})),
        None,
    )
    .await;
    assert_eq!(status, 200, "{rec}");
    let ctx = rec["context"].as_str().unwrap_or_default();
    assert!(ctx.contains("- which cache runs in production?"), "{ctx}");
    assert!(
        ctx.contains("- assistant: the zeppelin cache runs on a Redis cluster"),
        "{ctx}"
    );

    let (status, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/default/nodes/{mem_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200);
    let (_, rec) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "zeppelin cache"})),
        None,
    )
    .await;
    assert!(
        !rec.to_string().contains("Redis cluster in production"),
        "{rec}"
    );

    live.stop().await;
}

#[tokio::test]
async fn scopes_and_on_behalf_of_attribution_enforce_doc_304_rules() {
    let worker_secret = "superaligned-worker-secret-0123456789abcdef";
    let no_del_secret = "superaligned-no-del-secret-0123456789abcdef0";
    let reader_secret = "superaligned-reader-secret-0123456789abcdef";
    let writer_secret = "superaligned-writer-secret-0123456789abcdef";
    let alice_secret = "sup-alice-secret-0123456789abcdef0";
    let revoked_secret = "sup-revok-secret-0123456789abcdef0";
    let disabled_secret = "sup-disab-secret-0123456789abcdef0";
    let admin_secret = "sup-admin-secret-0123456789abcdef0";

    let auth_cfg = json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "svc-worker", "kind": "service", "name": "First-Party Worker"},
            {"id": "alice", "kind": "user", "name": "Alice"},
            {"id": "disabled-u", "kind": "user", "name": "Disabled", "disabled": true}
        ],
        "tokens": [
            {
                "id": "tok-admin",
                "user": "admin",
                "hash": token_hash(admin_secret),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "erase"]}
            },
            {
                "id": "tok-worker",
                "user": "svc-worker",
                "hash": token_hash(worker_secret),
                "delegate": true,
                "grants": {"*": ["read", "write", "lifecycle"]}
            },
            {
                "id": "tok-no-del",
                "user": "svc-worker",
                "hash": token_hash(no_del_secret),
                "delegate": false,
                "grants": {"*": ["read", "write"]}
            },
            {
                "id": "tok-reader",
                "user": "alice",
                "hash": token_hash(reader_secret),
                "grants": {"alpha_s": ["read"]}
            },
            {
                "id": "tok-writer",
                "user": "alice",
                "hash": token_hash(writer_secret),
                "grants": {"alpha_s": ["write"]}
            },
            {
                "id": "tok-alice",
                "user": "alice",
                "hash": token_hash(alice_secret),
                "delegate": true,
                "grants": {"alpha_s": ["read", "write", "erase"]}
            },
            {
                "id": "tok-revoked",
                "user": "alice",
                "hash": token_hash(revoked_secret),
                "revoked": true,
                "grants": {"*": ["read", "write"]}
            },
            {
                "id": "tok-disabled",
                "user": "disabled-u",
                "hash": token_hash(disabled_secret),
                "grants": {"*": ["read", "write"]}
            }
        ]
    });

    let (live, _dir) = start(auth_cfg).await;
    let port = live.port();

    for g in ["alpha_s", "beta_s"] {
        let (st, body) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": g, "ontology": "none"})),
            Some(admin_secret),
        )
        .await;
        assert_eq!(st, 201, "{body:?}");
    }

    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha_s/nodes",
        None,
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/beta_s/nodes",
        None,
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha_s/apply",
        Some(&json!({"operations": [{"op": "add_node", "type": "note"}]})),
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha_s/apply",
        Some(&json!({"operations": [{"op": "add_node", "type": "note"}]})),
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha_s/nodes",
        None,
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 403);

    let (st, written, _) = req_with_headers(
        port,
        "POST",
        "/v1/graphs/alpha_s/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Alice stores notes in Obsidian.",
                "category": "fact"
            }]
        })),
        Some(worker_secret),
        &[("Superaligned-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 200, "{written:?}");
    let node_id = written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("node id"))
        .to_owned();
    let (st, node) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha_s/nodes/{node_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{node:?}");
    assert_eq!(
        node["provenance"]["actor"],
        json!({
            "principal": "svc-worker",
            "token": "tok-worker",
            "onBehalfOf": {
                "principal": "alice",
                "token": "tok-alice"
            }
        })
    );

    let (st, denied_graph, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/beta_s/nodes",
        None,
        Some(worker_secret),
        &[("Superaligned-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_graph:?}");

    let (st, denied_scope, _) = req_with_headers(
        port,
        "DELETE",
        &format!("/v1/graphs/alpha_s/nodes/{node_id}"),
        None,
        Some(worker_secret),
        &[("Superaligned-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_scope:?}");

    let (st, denied_delegate, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/nodes",
        None,
        Some(no_del_secret),
        &[("Superaligned-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_delegate:?}");

    for bad_origin in ["tok-revoked", "tok-disabled", "tok-nonexistent"] {
        let (st, body, _) = req_with_headers(
            port,
            "GET",
            "/v1/graphs/alpha_s/nodes",
            None,
            Some(worker_secret),
            &[("Superaligned-On-Behalf-Of", bad_origin)],
        )
        .await;
        assert_eq!(st, 403, "{bad_origin}: {body:?}");
        assert_eq!(body["error"]["code"], "forbidden");
    }

    let (st, _, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/nodes",
        None,
        Some(worker_secret),
        &[("Superaligned-On-Behalf-Of", "   ")],
    )
    .await;
    assert_eq!(st, 400);
    let (st, _, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/nodes",
        None,
        Some(worker_secret),
        &[
            ("Superaligned-On-Behalf-Of", "tok-alice"),
            ("Superaligned-On-Behalf-Of", "tok-alice"),
        ],
    )
    .await;
    assert_eq!(st, 400);

    live.stop().await;
}

#[tokio::test]
async fn local_auth_mode_accepts_on_behalf_of_header() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, written, _) = req_with_headers(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Local worker attributed write.",
                "category": "fact"
            }]
        })),
        None,
        &[("Superaligned-On-Behalf-Of", "queued-origin-tok")],
    )
    .await;
    assert_eq!(st, 200, "{written:?}");
    let node_id = written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("node id"))
        .to_owned();
    let (st, node) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{node_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        node["provenance"]["actor"],
        json!({
            "principal": "local",
            "token": "local",
            "onBehalfOf": {
                "principal": "local",
                "token": "queued-origin-tok"
            }
        })
    );

    live.stop().await;
}
