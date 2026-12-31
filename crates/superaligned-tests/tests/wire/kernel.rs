#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

const ADMIN_TOK: &str = "adm-kn-111111111111111111111111111111111";
const ALPHA_RW_TOK: &str = "arw-kn-222222222222222222222222222222222";
const ALPHA_READ_TOK: &str = "ard-kn-333333333333333333333333333333333";
const DEFAULT_READ_TOK: &str = "drd-kn-444444444444444444444444444444444";

fn auth_extra() -> Value {
    json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada"},
            {"id": "bob", "kind": "user", "name": "Bob"}
        ],
        "tokens": [
            {
                "id": "ada-admin",
                "user": "ada",
                "hash": token_hash(ADMIN_TOK),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]},
                "revoked": false
            },
            {
                "id": "bob-alpha-rw",
                "user": "bob",
                "hash": token_hash(ALPHA_RW_TOK),
                "catalog": [],
                "grants": {"alpha": ["read", "write", "schema-admin"]},
                "revoked": false
            },
            {
                "id": "bob-alpha-read",
                "user": "bob",
                "hash": token_hash(ALPHA_READ_TOK),
                "catalog": [],
                "grants": {"alpha": ["read"]},
                "revoked": false
            },
            {
                "id": "bob-default-read",
                "user": "bob",
                "hash": token_hash(DEFAULT_READ_TOK),
                "catalog": [],
                "grants": {"default": ["read"]},
                "revoked": false
            }
        ]
    })
}

async fn start(extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("wire-kernel-");
    let live = start_on(&dir, extra).await;
    (live, dir)
}

async fn start_on(dir: &TempDir, extra: Value) -> Booted {
    let mut raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

async fn req(
    port: u16,
    token: Option<&str>,
    method: &str,
    target: &str,
    body: Option<Value>,
) -> Parsed {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    let body_str = match body {
        Some(v) => {
            headers.push(json!(["Content-Type", "application/json"]));
            v.to_string()
        }
        None => String::new(),
    };
    let spec = json!({
        "method": method,
        "target": target,
        "headers": headers,
        "body": body_str,
    });
    parse(&exchange(port, wire(&spec, &host)).await, &host)
}

async fn json_ok(
    port: u16,
    token: Option<&str>,
    method: &str,
    target: &str,
    body: Option<Value>,
) -> Value {
    let res = req(port, token, method, target, body).await;
    assert!(
        (200..300).contains(&res.status),
        "{method} {target} -> {}: {}",
        res.status,
        res.body
    );
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}: {}", res.body))
}

async fn mcp_raw(port: u16, token: Option<&str>, method: &str, params: Value) -> Value {
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    json_ok(port, token, "POST", "/mcp", Some(rpc)).await
}

async fn mcp_call(port: u16, token: Option<&str>, name: &str, args: Value) -> Value {
    let res = mcp_raw(
        port,
        token,
        "tools/call",
        json!({ "name": name, "arguments": args }),
    )
    .await;
    assert!(res.get("error").is_none(), "mcp {name} failed: {res}");
    let text = res["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing mcp text: {res}"));
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

#[tokio::test]
async fn pinned_channel_zero_keyword_bag_and_ewma_signal_folding() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_style", "schema": "metamodel"})),
    )
    .await;

    let style_ontology = json!({
        "name": "synthetic_style",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "person", "kind": "entity" },
            {
                "name": "style_rule",
                "extract_guidance": "Extract durable visual and layout standards with concrete exemplars.",
                "upsert_by": ["workspace", "name"],
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "intent", "value_type": "string" },
                    { "name": "workspace", "value_type": "string" },
                    { "name": "surface", "value_type": "string" },
                    { "name": "strength", "value_type": "number" },
                    { "name": "last_agent", "value_type": "string" }
                ]
            },
            {
                "name": "exemplar",
                "properties": [
                    { "name": "content", "value_type": "string", "required": true }
                ]
            },
            {
                "name": "anti_pattern",
                "properties": [
                    { "name": "content", "value_type": "string", "required": true }
                ]
            }
        ],
        "edge_types": [
            { "name": "about", "domain": ["fact"], "range": ["person"] },
            { "name": "prefer", "domain": ["style_rule"], "range": ["exemplar"] },
            { "name": "avoid", "domain": ["style_rule"], "range": ["anti_pattern"] }
        ],
        "channels": [
            {
                "name": "style_pinned",
                "mode": "pinned",
                "root_types": ["style_rule"],
                "match_fields": ["name", "intent"],
                "scope_fields": ["workspace"],
                "context_fields": ["surface"],
                "edge_groups": [
                    { "edges": ["prefer"], "label": "Prefer", "dedup_root": false, "include_closed": false },
                    { "edges": ["avoid"], "label": "Avoid", "dedup_root": false, "include_closed": false }
                ],
                "boost_prop": "strength",
                "max_items": 2,
                "max_share": 0.45,
                "small_budget_floor_tokens": 500,
                "priority": 10
            }
        ],
        "signals": [
            {
                "kind": "style.approved",
                "target_types": ["style_rule"],
                "ops": [
                    { "op": "ewma", "prop": "strength", "target": 1.0, "alpha": 0.4, "default": 0.5 },
                    { "op": "set", "prop": "last_agent", "value": "$agent", "when_present": "$agent" }
                ]
            },
            {
                "kind": "style.rejected",
                "target_types": ["style_rule"],
                "ops": [
                    { "op": "ewma", "prop": "strength", "target": 0.0, "alpha": 0.5, "default": 0.5 },
                    { "op": "attach_edge", "edge": "avoid", "node_type": "anti_pattern", "content_field": "avoid_example", "target": "root" }
                ]
            }
        ]
    });

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_style/schema/import",
        Some(style_ontology),
    )
    .await;

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "style_data", "schema": {"graph": "onto_style"}})),
    )
    .await;

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/style_data/apply",
        Some(json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "rule1",
                    "type": "style_rule",
                    "properties": {
                        "name": "Minimal Billing Surfaces",
                        "intent": "Keep payment screens calm and scannable",
                        "workspace": "web-app",
                        "surface": "ui",
                        "strength": 0.5
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "ex1",
                    "type": "exemplar",
                    "properties": {
                        "content": "Single-column forms with clear hierarchy"
                    }
                },
                {
                    "op": "add_edge",
                    "type": "prefer",
                    "from": "$rule1",
                    "to": "$ex1"
                }
            ]
        })),
    )
    .await;
    let rule_id = applied["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("rule id: {applied}"))
        .to_owned();

    let approved = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/style_data/events",
        Some(json!({
            "kind": "style.approved",
            "targets": [&rule_id],
            "agent": "codex",
            "workspace": "web-app"
        })),
    )
    .await;
    assert_eq!(approved["event"]["kind"], "style.approved");
    assert_eq!(approved["updatedNodes"], json!([&rule_id]));

    let after_approve = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/style_data/nodes/{rule_id}"),
        None,
    )
    .await;
    let s1 = after_approve["properties"]["strength"]
        .as_f64()
        .unwrap_or_else(|| panic!("strength missing: {after_approve}"));
    assert!((s1 - 0.7).abs() < 1e-6, "expected 0.7, got {s1}");
    assert_eq!(after_approve["properties"]["last_agent"], "codex");

    let rejected = mcp_call(
        port,
        None,
        "emit_event",
        json!({
            "graph": "style_data",
            "kind": "style.rejected",
            "target_id": &rule_id,
            "agent": "cursor",
            "workspace": "web-app",
            "payload": {
                "avoid_example": "Never stack nested modal drawers"
            }
        }),
    )
    .await;
    assert_eq!(rejected["event"]["kind"], "style.rejected");
    assert_eq!(rejected["updatedNodes"], json!([&rule_id]));

    let after_reject = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/style_data/nodes/{rule_id}"),
        None,
    )
    .await;
    let s2 = after_reject["properties"]["strength"]
        .as_f64()
        .unwrap_or_else(|| panic!("strength missing: {after_reject}"));
    assert!((s2 - 0.35).abs() < 1e-6, "expected 0.35, got {s2}");

    let recall_ui = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/style_data/recalls",
        Some(json!({
            "prompt": "build an invoice settings view",
            "workspace": "web-app",
            "contextTags": { "surface": "ui" },
            "budgetTokens": 600
        })),
    )
    .await;
    let ctx_ui = recall_ui["context"].as_str().unwrap_or("");
    assert!(
        ctx_ui.contains("[STYLE_RULE: Minimal Billing Surfaces"),
        "expected pinned style rule with 0 keyword overlap:\n{ctx_ui}"
    );
    assert!(
        ctx_ui.contains("Prefer:") && ctx_ui.contains("Single-column forms with clear hierarchy"),
        "expected Prefer exemplar:\n{ctx_ui}"
    );
    assert!(
        ctx_ui.contains("Avoid:") && ctx_ui.contains("Never stack nested modal drawers"),
        "expected Avoid anti_pattern attached by signal:\n{ctx_ui}"
    );

    let recall_cli = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/style_data/recalls",
        Some(json!({
            "prompt": "build an invoice settings view",
            "workspace": "web-app",
            "contextTags": { "surface": "cli" },
            "budgetTokens": 600
        })),
    )
    .await;
    let ctx_cli = recall_cli["context"].as_str().unwrap_or("");
    assert!(
        !ctx_cli.contains("Minimal Billing Surfaces"),
        "ui pinned rule must not inject for cli surface:\n{ctx_cli}"
    );

    let structures = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/style_data/structures",
        None,
    )
    .await;
    let channels = structures["channels"]
        .as_array()
        .unwrap_or_else(|| panic!("channels array: {structures}"));
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0]["name"], "style_pinned");
    assert_eq!(channels[0]["structures"].as_array().map(Vec::len), Some(1));

    live.stop().await;
}

#[tokio::test]
async fn transitive_multi_hop_reactive_rule_depth_3() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_chain", "schema": "metamodel"})),
    )
    .await;

    let chain_ontology = json!({
        "name": "transitive_chain",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "person", "kind": "entity" },
            {
                "name": "service",
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "status", "value_type": "string" },
                    { "name": "alert_reason", "value_type": "string" }
                ]
            },
            {
                "name": "module",
                "properties": [
                    { "name": "name", "value_type": "string", "required": true }
                ]
            }
        ],
        "edge_types": [
            { "name": "about", "domain": ["fact"], "range": ["person"] },
            { "name": "depends_on", "domain": ["service", "module"], "range": ["service", "module"] }
        ],
        "rules": [
            {
                "name": "upstream_closure_alert",
                "on": ["node_closed"],
                "walk_incoming": ["depends_on"],
                "max_depth": 3,
                "target_types": ["service"],
                "skip_when": { "prop": "status", "equals": "retired" },
                "set": {
                    "status": "degraded",
                    "alert_reason": "Upstream closed: {{trigger.label}}"
                }
            }
        ]
    });

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_chain/schema/import",
        Some(chain_ontology),
    )
    .await;

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "chain_data", "schema": {"graph": "onto_chain"}})),
    )
    .await;

    let seeded = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/chain_data/apply",
        Some(json!({
            "operations": [
                { "op": "add_node", "ref_id": "root", "type": "service", "properties": { "name": "checkout-api", "status": "healthy" } },
                { "op": "add_node", "ref_id": "retired", "type": "service", "properties": { "name": "old-api", "status": "retired" } },
                { "op": "add_node", "ref_id": "mid1", "type": "module", "properties": { "name": "session-layer" } },
                { "op": "add_node", "ref_id": "mid2", "type": "module", "properties": { "name": "token-signer" } },
                { "op": "add_node", "ref_id": "leaf", "type": "module", "properties": { "name": "legacy-auth" } },
                { "op": "add_edge", "type": "depends_on", "from": "$root", "to": "$mid1" },
                { "op": "add_edge", "type": "depends_on", "from": "$retired", "to": "$mid1" },
                { "op": "add_edge", "type": "depends_on", "from": "$mid1", "to": "$mid2" },
                { "op": "add_edge", "type": "depends_on", "from": "$mid2", "to": "$leaf" }
            ]
        })),
    )
    .await;
    let root_id = seeded["results"][0]["id"].as_str().unwrap().to_owned();
    let retired_id = seeded["results"][1]["id"].as_str().unwrap().to_owned();
    let leaf_id = seeded["results"][4]["id"].as_str().unwrap().to_owned();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/chain_data/apply",
        Some(json!({
            "operations": [
                { "op": "close_node", "id": &leaf_id }
            ]
        })),
    )
    .await;

    let root = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/chain_data/nodes/{root_id}"),
        None,
    )
    .await;
    assert_eq!(root["properties"]["status"], "degraded");
    assert_eq!(
        root["properties"]["alert_reason"],
        "Upstream closed: legacy-auth"
    );

    let retired = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/chain_data/nodes/{retired_id}"),
        None,
    )
    .await;
    assert_eq!(retired["properties"]["status"], "retired");
    assert!(retired["properties"].get("alert_reason").is_none());

    live.stop().await;
}

#[tokio::test]
async fn resumable_event_stream_cursor_and_per_graph_auth() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    let _ = json_ok(
        port,
        Some(ADMIN_TOK),
        "POST",
        "/v1/graphs",
        Some(json!({"name": "alpha", "schema": "default"})),
    )
    .await;

    let mut emitted_ids = Vec::new();
    for (idx, kind) in [
        "alpha.ping",
        "alpha.pong",
        "alpha.ping",
        "alpha.done",
        "alpha.ping",
    ]
    .iter()
    .enumerate()
    {
        let resp = json_ok(
            port,
            Some(ALPHA_RW_TOK),
            "POST",
            "/v1/graphs/alpha/events",
            Some(json!({
                "kind": kind,
                "agent": "tester",
                "workspace": "ws-alpha",
                "payload": { "seq": idx }
            })),
        )
        .await;
        emitted_ids.push(resp["event"]["id"].as_i64().unwrap());
    }

    let read_write_denied = req(
        port,
        Some(ALPHA_READ_TOK),
        "POST",
        "/v1/graphs/alpha/events",
        Some(json!({"kind": "alpha.nope"})),
    )
    .await;
    assert_eq!(read_write_denied.status, 403);

    let wrong_graph_denied = req(
        port,
        Some(DEFAULT_READ_TOK),
        "GET",
        "/v1/graphs/alpha/events?after=0&limit=10",
        None,
    )
    .await;
    assert_eq!(wrong_graph_denied.status, 403);

    let page1 = json_ok(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        "/v1/graphs/alpha/events?after=0&limit=2",
        None,
    )
    .await;
    let p1_ids: Vec<i64> = page1["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(p1_ids, vec![emitted_ids[0], emitted_ids[1]]);
    assert_eq!(page1["nextCursor"], emitted_ids[1]);

    let page2 = json_ok(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        &format!("/v1/graphs/alpha/events?after={}&limit=2", emitted_ids[1]),
        None,
    )
    .await;
    let p2_ids: Vec<i64> = page2["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(p2_ids, vec![emitted_ids[2], emitted_ids[3]]);
    assert_eq!(page2["nextCursor"], emitted_ids[3]);

    let page3 = json_ok(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        &format!("/v1/graphs/alpha/events?after={}&limit=2", emitted_ids[3]),
        None,
    )
    .await;
    let p3_ids: Vec<i64> = page3["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(p3_ids, vec![emitted_ids[4]]);
    assert_eq!(page3["nextCursor"], emitted_ids[4]);

    let filtered = json_ok(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        "/v1/graphs/alpha/events?after=0&kind=alpha.ping,alpha.done&limit=10",
        None,
    )
    .await;
    let f_ids: Vec<i64> = filtered["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        f_ids,
        vec![
            emitted_ids[0],
            emitted_ids[2],
            emitted_ids[3],
            emitted_ids[4]
        ]
    );

    live.stop().await;
}

#[tokio::test]
async fn events_can_be_read_from_a_moment_on() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let mut sent = Vec::new();
    for _ in 0..3 {
        let body = json!({"kind": "session.usage"});
        let resp = json_ok(port, None, "POST", "/v1/graphs/default/events", Some(body)).await;
        sent.push(resp["event"].clone());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let read = async |query: &str| {
        let path = format!("/v1/graphs/default/events?kind=session.usage&{query}");
        let page = json_ok(port, None, "GET", &path, None).await;
        page["events"].as_array().cloned().unwrap_or_default()
    };
    let at = sent[1]["at"].as_str().unwrap_or_default();
    assert_eq!(read(&format!("since={at}")).await, sent[1..]);
    assert_eq!(
        read(&format!("since={at}&after={}", sent[1]["id"])).await,
        sent[2..]
    );
    assert_eq!(read("since=2020-01-01").await, sent);
    assert!(read("since=9999-12-31T23:59:59-01:00").await.is_empty());

    let path = "/v1/graphs/default/events?since=yesterday";
    let bad = req(port, None, "GET", path, None).await;
    assert_eq!(bad.status, 400);

    live.stop().await;
}

#[tokio::test]
async fn ontology_mechanisms_import_export_round_trip() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_rt", "schema": "metamodel"})),
    )
    .await;

    let doc = json!({
        "name": "kernel_roundtrip",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "person", "kind": "entity" },
            {
                "name": "guide",
                "extract_guidance": "Capture actionable guidelines with concrete checks.",
                "upsert_by": ["workspace", "name"],
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "workspace", "value_type": "string" },
                    { "name": "surface", "value_type": "string" },
                    { "name": "strength", "value_type": "number" },
                    { "name": "lifecycle", "value_type": "string" },
                    { "name": "review_reason", "value_type": "string" }
                ]
            },
            {
                "name": "tip",
                "properties": [
                    { "name": "content", "value_type": "string", "required": true }
                ]
            }
        ],
        "edge_types": [
            { "name": "about", "domain": ["fact"], "range": ["person"] },
            { "name": "has_tip", "domain": ["guide"], "range": ["tip"] },
            { "name": "relies_on", "domain": ["guide"], "range": ["fact"] }
        ],
        "channels": [
            {
                "name": "guide_pinned",
                "mode": "pinned",
                "root_types": ["guide"],
                "match_fields": ["name"],
                "scope_fields": ["workspace"],
                "context_fields": ["surface"],
                "edge_groups": [
                    { "edges": ["has_tip"], "label": "Tips", "dedup_root": false, "include_closed": false }
                ],
                "boost_prop": "strength",
                "alert_prop": "review_reason",
                "max_items": 3,
                "max_share": 0.4,
                "small_budget_floor_tokens": 450,
                "priority": 5
            }
        ],
        "rules": [
            {
                "name": "flag_guide",
                "on": ["node_closed", "node_retracted"],
                "walk_incoming": ["relies_on"],
                "max_depth": 2,
                "target_types": ["guide"],
                "set": { "review_reason": "Changed: {{trigger.label}}" }
            }
        ],
        "lifecycle_rules": [
            {
                "target_types": ["guide"],
                "when_prop_equals": { "prop": "lifecycle", "equals": "active" },
                "idle_days_gt": 45,
                "set": { "lifecycle": "dormant" }
            }
        ],
        "signals": [
            {
                "kind": "guide.upvoted",
                "target_types": ["guide"],
                "ops": [
                    { "op": "ewma", "prop": "strength", "target": 1.0, "alpha": 0.3, "default": 0.5 }
                ]
            }
        ]
    });

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_rt/schema/import",
        Some(doc),
    )
    .await;

    let exported = json_ok(port, None, "GET", "/v1/graphs/onto_rt/schema", None).await;
    let guide_nt = exported["node_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|nt| nt["name"] == "guide")
        .unwrap_or_else(|| panic!("guide node_type missing: {exported}"));
    assert_eq!(
        guide_nt["extract_guidance"],
        "Capture actionable guidelines with concrete checks."
    );
    assert_eq!(guide_nt["upsert_by"], json!(["workspace", "name"]));

    assert_eq!(exported["channels"].as_array().map(Vec::len), Some(1));
    assert_eq!(exported["channels"][0]["name"], "guide_pinned");
    assert_eq!(exported["channels"][0]["mode"], "pinned");
    assert_eq!(
        exported["channels"][0]["context_fields"],
        json!(["surface"])
    );
    assert_eq!(exported["rules"].as_array().map(Vec::len), Some(1));
    assert_eq!(exported["rules"][0]["name"], "flag_guide");
    assert_eq!(exported["rules"][0]["max_depth"], 2);
    assert_eq!(
        exported["lifecycle_rules"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(exported["lifecycle_rules"][0]["idle_days_gt"], 45);
    assert_eq!(exported["signals"].as_array().map(Vec::len), Some(1));
    assert_eq!(exported["signals"][0]["kind"], "guide.upvoted");

    let bad = req(
        port,
        None,
        "POST",
        "/v1/graphs/onto_rt/schema/import",
        Some(json!({
            "name": "bad_depth",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true },
                { "name": "person", "kind": "entity" }
            ],
            "edge_types": [
                { "name": "about", "domain": ["fact"], "range": ["person"] }
            ],
            "rules": [
                {
                    "name": "too_deep",
                    "on": ["node_closed"],
                    "walk_incoming": ["about"],
                    "max_depth": 9,
                    "target_types": ["fact"],
                    "set": { "x": "y" }
                }
            ]
        })),
    )
    .await;
    assert_eq!(bad.status, 400, "{}", bad.body);

    live.stop().await;
}

#[tokio::test]
async fn playbooks_parity_recovered_guards_custom_props_and_mcp_validation() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_ops", "schema": "metamodel"})),
    )
    .await;

    let ops_ontology = json!({
        "name": "ops_runbook",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "principle", "kind": "category" },
            { "name": "person", "kind": "entity" },
            {
                "name": "runbook",
                "role": "composite",
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "intent", "value_type": "string" },
                    { "name": "workspace", "value_type": "string" },
                    { "name": "severity", "value_type": "string" }
                ]
            },
            {
                "name": "stage",
                "role": "composite_item",
                "properties": [
                    { "name": "title", "value_type": "string", "required": true },
                    { "name": "action", "value_type": "string", "required": true },
                    { "name": "timeout_sec", "value_type": "integer" }
                ]
            }
        ],
        "edge_types": [
            { "name": "about", "domain": ["fact", "principle"], "range": ["person"] },
            { "name": "begins_with", "domain": ["runbook"], "range": ["stage"], "role": "entry" },
            { "name": "followed_by", "domain": ["stage"], "range": ["stage"], "role": "sequence" },
            { "name": "guarded_by", "domain": ["runbook", "stage"], "range": ["fact", "principle"], "role": "guard" },
            { "name": "relies_on", "domain": ["runbook", "stage"], "range": ["fact", "principle", "person"], "role": "dependency" },
            { "name": "fallback_to", "domain": ["stage"], "range": ["stage"], "role": "recovery" }
        ]
    });

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_ops/schema/import",
        Some(ops_ontology),
    )
    .await;

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "ops_data", "schema": {"graph": "onto_ops"}})),
    )
    .await;

    let seeded = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops_data/apply",
        Some(json!({
            "operations": [
                {
                    "op": "write",
                    "ref_id": "root_guard",
                    "content": "Verify pager rotation before failover",
                    "category": "principle",
                    "workspace": "ops-repo"
                },
                {
                    "op": "add_node",
                    "ref_id": "rb",
                    "type": "runbook",
                    "properties": {
                        "name": "Database Failover Drill",
                        "intent": "Promote standby replica during primary outage",
                        "workspace": "ops-repo",
                        "severity": "SEV1"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "stage",
                    "properties": {
                        "title": "Promote Replica",
                        "action": "pg_ctl promote -D /var/lib/pg",
                        "timeout_sec": 30
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "fb",
                    "type": "stage",
                    "properties": {
                        "title": "Restore Snapshot",
                        "action": "wal-g backup-fetch /var/lib/pg LATEST"
                    }
                },
                { "op": "add_edge", "type": "begins_with", "from": "$rb", "to": "$s1" },
                { "op": "add_edge", "type": "guarded_by", "from": "$rb", "to": "$root_guard" },
                { "op": "add_edge", "type": "fallback_to", "from": "$s1", "to": "$fb" }
            ]
        })),
    )
    .await;
    let rb_id = seeded["results"][1]["id"].as_str().unwrap().to_owned();
    let s1_id = seeded["results"][2]["id"].as_str().unwrap().to_owned();

    let listed = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/ops_data/playbooks",
        None,
    )
    .await;
    let pb = &listed["playbooks"][0];
    assert_eq!(pb["guards"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        pb["guards"][0]["content"],
        "Verify pager rotation before failover"
    );

    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops_data/recalls",
        Some(json!({
            "prompt": "run the database failover drill and promote standby replica",
            "workspace": "ops-repo",
            "budgetTokens": 600
        })),
    )
    .await;
    let ctx = recalled["context"].as_str().unwrap_or("");
    assert!(
        ctx.contains("severity=SEV1"),
        "missing root custom prop:\n{ctx}"
    );
    assert!(
        ctx.contains("timeout_sec=30"),
        "missing step custom prop:\n{ctx}"
    );
    assert!(
        ctx.contains("Restore Snapshot: wal-g backup-fetch /var/lib/pg LATEST"),
        "missing recovery target title + action:\n{ctx}"
    );

    let recovered = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "graph": "ops_data",
            "id": &rb_id,
            "outcome": "recovered",
            "agent": "codex",
            "failed_step_id": &s1_id,
            "note": "replica lagged behind wal",
            "guard_content": "Check replication lag is under 1MB before promoting",
            "recovery": "Wait 5s and recheck pg_stat_replication"
        }),
    )
    .await;
    assert_eq!(recovered["ok"], true);
    assert_eq!(recovered["playbook"]["lifecycle"], "active");
    assert_eq!(recovered["playbook"]["successCount"], 1);
    assert_eq!(recovered["playbook"]["failureCount"], 1);
    let step_guards = recovered["playbook"]["steps"][0]["guards"]
        .as_array()
        .unwrap();
    assert_eq!(step_guards.len(), 1);
    assert_eq!(step_guards[0]["type"], "principle");

    let failed_keep_active = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "graph": "ops_data",
            "id": &rb_id,
            "outcome": "failed",
            "agent": "codex",
            "note": "transient network blip",
            "mark_stale": false
        }),
    )
    .await;
    assert_eq!(failed_keep_active["playbook"]["lifecycle"], "active");
    assert_eq!(failed_keep_active["playbook"]["failureCount"], 2);

    let events = json_ok(
        port,
        None,
        "GET",
        "/v1/graphs/ops_data/events?after=0&limit=10",
        None,
    )
    .await;
    let kinds: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert_eq!(kinds, vec!["playbook.recovered", "playbook.failed"]);

    let tools_list = mcp_raw(port, None, "tools/list", json!({})).await;
    let tools = tools_list["result"]["tools"].as_array().unwrap();
    let batch_tool = tools.iter().find(|t| t["name"] == "batch").unwrap();
    let write_variant = batch_tool["inputSchema"]["properties"]["operations"]["items"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["op"]["const"] == "write")
        .unwrap();
    assert_eq!(
        write_variant["properties"]["subject"]["enum"],
        json!(["user", "agent", "world"])
    );
    assert!(
        write_variant["properties"]["sources"]["items"]["properties"]
            .get("observedAt")
            .is_some()
    );

    let bad_source = mcp_raw(
        port,
        None,
        "tools/call",
        json!({
            "name": "batch",
            "arguments": {
                "operations": [{
                    "op": "write",
                    "content": "test memory",
                    "category": "fact",
                    "sources": [{"quote": "hi", "bogus_field": "x"}]
                }]
            }
        }),
    )
    .await;
    assert_eq!(bad_source["error"]["code"], -32602);
    let err_msg = bad_source["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains(
            "valid fields: kind, id, url, title, author, channel, observedAt, quote, turnId"
        ),
        "expected valid fields hint, got: {err_msg}"
    );

    live.stop().await;
}

async fn database(dir: &TempDir) -> tokio_postgres::Client {
    let url = superaligned_engine::store::testing::database_url();
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(conn);
    run(&client, &format!("set search_path to \"{}\"", dir.schema())).await;
    client
}

async fn run(db: &tokio_postgres::Client, text: &str) {
    db.batch_execute(text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
}

async fn when_the_key_is_stored(db: &tokio_postgres::Client, event: &str, action: &str) {
    run(
        db,
        &format!(
            "create or replace function on_key() returns trigger language plpgsql as $$ begin {action}; return new; end $$; \
             create or replace trigger on_key before {event} on idempotency for each row execute function on_key()"
        ),
    )
    .await;
}

async fn hold_saves(db: &tokio_postgres::Client) {
    let lock = "pg_advisory_xact_lock(hashtextextended(tg_table_schema, 0))";
    when_the_key_is_stored(db, "insert", &format!("perform {lock}")).await;
    run(
        db,
        "select pg_advisory_lock(hashtextextended(current_schema(), 0))",
    )
    .await;
}

async fn waiting(db: &tokio_postgres::Client, behind: &str) {
    let first =
        "select pid from pg_stat_activity where pg_backend_pid() = any(pg_blocking_pids(pid))";
    let sql = match behind {
        "test" => format!("select count(*) from ({first}) f"),
        _ => format!(
            "select count(*) from pg_stat_activity a, ({first}) f where f.pid = any(pg_blocking_pids(a.pid))"
        ),
    };
    for _ in 0..1200 {
        let row = db
            .query_one(&sql, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        if row.get::<_, i64>(0) > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no save waits behind the {behind}");
}

fn one_save(key: &str, content: &str) -> Value {
    json!({
        "idempotency_key": key,
        "operations": [{"op": "write", "content": content, "category": "fact"}],
    })
}

async fn saved(port: u16) -> Value {
    json_ok(port, None, "GET", "/v1/graphs/default/stats", None).await["nodes"].clone()
}

const APPLY: &str = "/v1/graphs/default/apply";

#[tokio::test]
async fn the_same_save_at_the_same_moment_is_stored_once() {
    let (live, dir) = start(json!({})).await;
    let twin = start_on(&dir, json!({})).await;
    let db = database(&dir).await;
    hold_saves(&db).await;

    let mut same = tokio::task::JoinSet::new();
    for port in [live.port(), twin.port()] {
        let body = one_save("k", "Ada likes tea");
        same.spawn(mcp_call(port, None, "batch", body.clone()));
        same.spawn(async move { json_ok(port, None, "POST", APPLY, Some(body)).await });
    }
    waiting(&db, "test").await;
    waiting(&db, "first save").await;
    let port = twin.port();
    let other = tokio::spawn(async move {
        let body = one_save("k", "Ada likes coffee");
        req(port, None, "POST", APPLY, Some(body)).await
    });
    run(&db, "select pg_advisory_unlock_all()").await;

    let answers = same.join_all().await;
    let fresh = answers.iter().filter(|a| a["idempotent_replay"] == false);
    assert_eq!(fresh.count(), 1, "{answers:?}");
    for answer in &answers {
        assert_eq!(answer["results"][0]["kind"], "written", "{answer}");
        assert_eq!(answer["results"], answers[0]["results"]);
    }
    let other = other.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(other.status, 409, "{}", other.body);
    assert_eq!(saved(port).await, 1);

    twin.stop().await;
    live.stop().await;
}

#[tokio::test]
async fn a_save_that_was_cut_off_is_stored_once_when_it_is_sent_again() {
    let (live, dir) = start(json!({})).await;
    let port = live.port();
    let db = database(&dir).await;
    let send = move |key: &'static str| req(port, None, "POST", APPLY, Some(one_save(key, key)));
    let again = async |key: &'static str| {
        let res = send(key).await;
        assert_eq!(res.status, 200, "{key}: {}", res.body);
        let answer: Value = serde_json::from_str(&res.body).unwrap_or_default();
        answer["results"].clone()
    };

    when_the_key_is_stored(&db, "insert", "raise exception 'stopped'").await;
    let res = send("before the key").await;
    assert_eq!(res.status, 500, "{}", res.body);
    assert_eq!(saved(port).await, 0);
    run(&db, "drop trigger on_key on idempotency").await;
    let first = again("before the key").await;
    assert_eq!(again("before the key").await, first);
    assert_eq!(saved(port).await, 1);

    when_the_key_is_stored(&db, "update", "raise exception 'stopped'").await;
    let first = again("after the commit").await;
    assert_eq!(again("after the commit").await, first);
    assert_eq!(saved(port).await, 2);

    hold_saves(&db).await;
    let gone = tokio::spawn(send("nobody waits"));
    waiting(&db, "test").await;
    gone.abort();
    let (first, ()) = tokio::join!(again("nobody waits"), async {
        waiting(&db, "test").await;
        run(&db, "select pg_advisory_unlock_all()").await;
    });
    assert_eq!(first[0]["kind"], "written", "{first}");
    assert_eq!(again("nobody waits").await, first);
    assert_eq!(saved(port).await, 3);

    live.stop().await;
}

#[tokio::test]
async fn every_tool_that_saves_gives_the_same_answer_to_the_same_key() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let id = async |tool: &str, args: Value| {
        let res = mcp_call(port, None, tool, args).await;
        res["results"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let old = id(
        "remember",
        json!({"content": "Ada likes tea", "type": "preference"}),
    )
    .await;
    let wrong = id("remember", json!({"content": "Ada likes milk"})).await;
    let ada = id("entity_create", json!({"type": "person", "name": "Ada"})).await;
    let acme = id("entity_create", json!({"type": "company", "name": "Acme"})).await;
    for (tool, mut args) in [
        ("batch", one_save("", "Ada lives in Rome")),
        ("remember", json!({"content": "Ada lives in Rome"})),
        ("update", json!({"id": old, "attrs": {"drink": "tea"}})),
        (
            "update",
            json!({"id": ada, "type": "person", "valid_at": "2026-01-01"}),
        ),
        ("correct", json!({"id": old, "content": "Ada likes coffee"})),
        ("retract", json!({"id": wrong})),
        ("link", json!({"from": ada, "type": "part_of", "to": acme})),
        ("entity_create", json!({"type": "person", "name": "Bo"})),
        ("entity_close", json!({"id": acme})),
    ] {
        args["idempotency_key"] = json!(format!("{tool} {args}"));
        let first = mcp_call(port, None, tool, args.clone()).await;
        let mut again = mcp_call(port, None, tool, args).await;
        assert_eq!(first["idempotent_replay"], false, "{tool}: {first}");
        assert_eq!(again["idempotent_replay"], true, "{tool}: {again}");
        again["idempotent_replay"] = json!(false);
        assert_eq!(again, first, "{tool}");
    }
    live.stop().await;
}

#[tokio::test]
async fn a_repeat_gets_the_first_answer_after_the_memory_was_changed_closed_or_erased() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let repeat = async |tool: &str, args: &Value| {
        let args = json!({"name": tool, "arguments": args});
        mcp_raw(port, None, "tools/call", args).await
    };
    for change in ["changed", "closed", "erased"] {
        for tool in ["update", "correct"] {
            let (maker, made) = match tool {
                "update" => ("entity_create", json!({"type": "person", "name": change})),
                _ => (
                    "remember",
                    json!({"content": format!("Ada {change} tea"), "type": "preference"}),
                ),
            };
            let made = mcp_call(port, None, maker, made).await;
            let id = made["results"][0]["id"].as_str().unwrap_or_default();
            let mut args = match tool {
                "update" => json!({"id": id, "type": "person", "valid_at": "2026-01-01"}),
                _ => json!({"id": id, "content": format!("Ada {change} coffee")}),
            };
            args["idempotency_key"] = json!(format!("{tool} {change}"));
            let first = mcp_call(port, None, tool, args.clone()).await;
            assert_eq!(first["idempotent_replay"], false, "{tool} {change}");

            let node = format!("/v1/graphs/default/nodes/{id}");
            match change {
                "changed" => {
                    let new = match tool {
                        "update" => {
                            json!({"id": id, "type": "agent", "properties": {"name": "Bo"}})
                        }
                        _ => json!({"id": id, "attrs": {"drink": "water"}}),
                    };
                    let done = mcp_call(port, None, "update", new).await;
                    assert_eq!(done["results"][0]["changed"], true, "{done}");
                }
                "closed" => {
                    let op = match tool {
                        "update" => json!({"op": "close_node", "id": id}),
                        _ => {
                            json!({"op": "update_lifecycle", "target_id": id, "status": "archived"})
                        }
                    };
                    let body = json!({ "operations": [op] });
                    json_ok(port, None, "POST", APPLY, Some(body)).await;
                }
                _ => {
                    json_ok(port, None, "DELETE", &node, None).await;
                }
            }
            let gone = change == "erased" || (change == "closed" && tool == "update");
            let found = req(port, None, "GET", &node, None).await.status;
            assert_eq!(found, if gone { 404 } else { 200 }, "{tool} {change}");

            let before = saved(port).await;
            let again = mcp_call(port, None, tool, args.clone()).await;
            assert_eq!(again["idempotent_replay"], true, "{tool} {change}: {again}");
            assert_eq!(again["results"], first["results"], "{tool} {change}");

            let mut other = args.clone();
            match tool {
                "update" => other["valid_at"] = json!("2026-02-02"),
                _ => other["content"] = json!("Ada likes water"),
            }
            let other = repeat(tool, &other).await;
            assert_eq!(other["error"]["data"]["code"], "conflict", "{other}");
            assert_eq!(saved(port).await, before, "{tool} {change}");

            if tool == "update" && gone {
                args["idempotency_key"] = json!(format!("new {change}"));
                let new = repeat(tool, &args).await;
                assert_eq!(new["error"]["data"]["code"], "not_found", "{new}");
            }
        }
    }
    live.stop().await;
}

async fn refusal(port: u16, way: &str, body: &Value) -> Value {
    if way == APPLY {
        let res = req(port, None, "POST", APPLY, Some(body.clone())).await;
        let answer: Value = serde_json::from_str(&res.body).unwrap_or_default();
        return answer["error"]["code"].clone();
    }
    let args = json!({"name": way, "arguments": body});
    mcp_raw(port, None, "tools/call", args).await["error"]["data"]["code"].clone()
}

#[tokio::test]
async fn a_short_update_never_shares_its_answer_with_a_set_node() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let mut seen = Vec::new();
    let mut wanted = Vec::new();
    for way in ["batch", APPLY] {
        for short_first in [true, false] {
            let key = format!("{way} {short_first}");
            let made = json!({"type": "person", "name": key});
            let made = mcp_call(port, None, "entity_create", made).await;
            let id = made["results"][0]["id"].as_str().unwrap_or_default();
            let short = json!({"id": id, "type": "person", "idempotency_key": key});
            let op = json!({"op": "set_node", "id": id, "type": "person"});
            let bare = json!({"operations": [op], "idempotency_key": key});
            let (first, second, props) = if short_first {
                (("update", &short), (way, &bare), json!({"name": key}))
            } else {
                ((way, &bare), ("update", &short), json!({}))
            };

            assert_eq!(refusal(port, first.0, first.1).await, Value::Null, "{key}");
            let code = refusal(port, second.0, second.1).await;
            let node = format!("/v1/graphs/default/nodes/{id}");
            let node = json_ok(port, None, "GET", &node, None).await;
            seen.push((key.clone(), code, node["properties"].clone()));
            wanted.push((key, json!("conflict"), props));
        }
    }
    assert_eq!(seen, wanted);
    live.stop().await;
}

#[tokio::test]
async fn a_short_correct_never_shares_its_answer_with_its_batch_form() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    for way in ["batch", APPLY] {
        for short_first in [true, false] {
            let key = format!("{way} {short_first}");
            let made = json!({"content": format!("Ada {key} tea"), "type": "preference"});
            let made = mcp_call(port, None, "remember", made).await;
            let id = made["results"][0]["id"].as_str().unwrap_or_default();
            let content = format!("Ada {key} coffee");
            let short =
                json!({"id": id, "content": content, "reason": "new", "idempotency_key": key});
            let bare = json!({
                "operations": [
                    {
                        "op": "write",
                        "ref_id": "c1",
                        "content": content,
                        "origin": "explicit",
                        "status": "active",
                        "supersedes": [id],
                        "supersession_cause": "correction",
                        "retraction_reason": "new",
                    },
                    {"op": "add_edge", "type": "corrects", "from": "c1", "to": id},
                ],
                "idempotency_key": key,
            });
            let mut full = bare.clone();
            full["operations"][0]["category"] = json!("preference");
            let (first, second) = if short_first {
                (("correct", &short), (way, &full))
            } else {
                ((way, &full), ("correct", &short))
            };

            assert_eq!(refusal(port, way, &bare).await, "invalid_request", "{key}");
            assert_eq!(refusal(port, first.0, first.1).await, Value::Null, "{key}");
            let before = saved(port).await;
            assert_eq!(refusal(port, way, &bare).await, "invalid_request", "{key}");
            assert_eq!(refusal(port, second.0, second.1).await, "conflict", "{key}");
            assert_eq!(saved(port).await, before, "{key}");
        }
    }
    live.stop().await;
}
