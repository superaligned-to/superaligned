#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

const ADMIN_TOK: &str = "adm-mcp-11111111111111111111111111111111";
const ALPHA_RW_TOK: &str = "arw-mcp-22222222222222222222222222222222";
const ALPHA_READ_TOK: &str = "ard-mcp-33333333333333333333333333333333";
const DEFAULT_READ_TOK: &str = "drd-mcp-44444444444444444444444444444444";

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
    let dir = temp_dir("mcp-graph-");
    let mut raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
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

async fn mcp_rpc(port: u16, token: Option<&str>, method: &str, params: Value) -> Value {
    mcp_rpc_at(port, "/mcp", token, method, params).await
}

async fn mcp_rpc_at(
    port: u16,
    target: &str,
    token: Option<&str>,
    method: &str,
    params: Value,
) -> Value {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![
        json!(["Host", "{host}"]),
        json!(["Content-Type", "application/json"]),
    ];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let spec = json!({
        "method": "POST",
        "target": target,
        "headers": headers,
        "body": rpc.to_string(),
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    assert_eq!(res.status, 200, "unexpected HTTP status: {}", res.body);
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}: {}", res.body))
}

async fn call_ok(port: u16, token: &str, name: &str, args: Value) -> Value {
    let body = mcp_rpc(
        port,
        Some(token),
        "tools/call",
        json!({"name": name, "arguments": args}),
    )
    .await;
    assert!(body.get("error").is_none(), "{name} failed: {body}");
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{name} missing text content: {body}"));
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

async fn call_err(port: u16, token: &str, name: &str, args: Value) -> Value {
    let body = mcp_rpc(
        port,
        Some(token),
        "tools/call",
        json!({"name": name, "arguments": args}),
    )
    .await;
    assert!(
        body.get("error").is_some(),
        "{name} unexpectedly succeeded: {body}"
    );
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_cover_graphs_ontology_mutations_retrieval_and_projections() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    let created_onto = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "onto_svc", "schema": "metamodel"}),
    )
    .await;
    assert_eq!(created_onto["name"], "onto_svc");

    let imported = call_ok(
        port,
        ADMIN_TOK,
        "schema_import",
        json!({
            "graph": "onto_svc",
            "name": "onto_svc",
            "node_types": [
                {
                    "name": "service",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true},
                        {"name": "tier", "value_type": "string", "required": false},
                        {"name": "rank", "value_type": "number", "required": false}
                    ]
                },
                {
                    "name": "owner",
                    "properties": [
                        {"name": "team", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {"name": "depends_on", "domain": ["service"], "range": ["service"], "weight": 0.9},
                {"name": "owned_by", "domain": ["service"], "range": ["owner"], "weight": 0.8}
            ]
        }),
    )
    .await;
    assert_eq!(imported["node_types"], 2);
    assert_eq!(imported["edge_types"], 2);

    let onto_json = call_ok(port, ADMIN_TOK, "schema_get", json!({"graph": "onto_svc"})).await;
    assert_eq!(onto_json["node_types"].as_array().map(Vec::len), Some(2));

    let created_alpha = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "alpha", "schema": {"graph": "onto_svc", "revision": 1}}),
    )
    .await;
    assert_eq!(created_alpha["schema"]["mode"], "pinned");

    let created_beta = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "beta", "schema": "none"}),
    )
    .await;
    assert_eq!(created_beta["name"], "beta");

    let bound_beta = call_ok(
        port,
        ADMIN_TOK,
        "schema_bind",
        json!({"graph": "beta", "schema": "onto_svc@1"}),
    )
    .await;
    assert_eq!(bound_beta["name"], "beta");
    assert_eq!(bound_beta["schema"]["mode"], "pinned");
    assert_eq!(bound_beta["schema"]["graph"], "onto_svc");
    assert_eq!(bound_beta["schema"]["revision"], 1);

    let unbound_beta = call_ok(
        port,
        ADMIN_TOK,
        "schema_bind",
        json!({"graph": "beta", "schema": "none"}),
    )
    .await;
    assert_eq!(unbound_beta["schema"]["mode"], "none");

    let listed_graphs = call_ok(port, ADMIN_TOK, "graph_list", json!({})).await;
    let names: Vec<&str> = listed_graphs["graphs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert!(
        names.contains(&"alpha") && names.contains(&"beta"),
        "{listed_graphs}"
    );

    let got_alpha = call_ok(port, ALPHA_RW_TOK, "graph_get", json!({"graph": "alpha"})).await;
    assert_eq!(got_alpha["name"], "alpha");

    let applied = call_ok(
        port,
        ALPHA_RW_TOK,
        "batch",
        json!({
            "graph": "alpha",
            "idempotency_key": "seed-alpha-1",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "api",
                    "type": "service",
                    "content": "Billing checkout gateway service",
                    "properties": {"name": "billing-api", "tier": "critical", "rank": 10},
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "db",
                    "type": "service",
                    "content": "Primary ledger postgres cluster",
                    "properties": {"name": "ledger-db", "tier": "critical", "rank": 5},
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "team",
                    "type": "owner",
                    "properties": {"team": "platform"},
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_edge",
                    "ref_id": "dep1",
                    "type": "depends_on",
                    "from": "api",
                    "to": "db",
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_edge",
                    "ref_id": "own1",
                    "type": "owned_by",
                    "from": "db",
                    "to": "team",
                    "valid_at": "2025-01-01T00:00:00Z"
                }
            ]
        }),
    )
    .await;
    let results = applied["results"]
        .as_array()
        .unwrap_or_else(|| panic!("{applied}"));
    assert_eq!(results.len(), 5, "{applied}");
    let api_id = results[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{applied}"));
    let db_id = results[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{applied}"));
    let team_id = results[2]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{applied}"));
    let dep_edge_id = results[3]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{applied}"));

    let nodes = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({"graph": "alpha", "type": "service"}),
    )
    .await;
    assert_eq!(nodes["nodes"].as_array().map(Vec::len), Some(2), "{nodes}");
    assert_eq!(nodes["has_more"], false, "{nodes}");

    let nodes_p1 = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({"graph": "alpha", "type": "service", "limit": 1, "offset": 0}),
    )
    .await;
    assert_eq!(
        nodes_p1["nodes"].as_array().map(Vec::len),
        Some(1),
        "{nodes_p1}"
    );
    assert_eq!(nodes_p1["has_more"], true, "{nodes_p1}");
    assert_eq!(nodes_p1["next_offset"], 1, "{nodes_p1}");

    let nodes_p2 = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({"graph": "alpha", "type": "service", "limit": 1, "offset": 1}),
    )
    .await;
    assert_eq!(
        nodes_p2["nodes"].as_array().map(Vec::len),
        Some(1),
        "{nodes_p2}"
    );
    assert_eq!(nodes_p2["has_more"], false, "{nodes_p2}");
    assert!(nodes_p2.get("next_offset").is_none(), "{nodes_p2}");

    let edges_p1 = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({"graph": "alpha", "kind": "edges", "limit": 1, "offset": 0}),
    )
    .await;
    assert_eq!(
        edges_p1["edges"].as_array().map(Vec::len),
        Some(1),
        "{edges_p1}"
    );
    assert_eq!(edges_p1["has_more"], true, "{edges_p1}");
    assert_eq!(edges_p1["next_offset"], 1, "{edges_p1}");

    let queried_p2 = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({
            "graph": "alpha",
            "type": "service",
            "where": {"tier": "critical"},
            "order_by": "rank",
            "order": "desc",
            "limit": 1,
            "offset": 1
        }),
    )
    .await;
    assert_eq!(queried_p2["nodes"][0]["id"], db_id, "{queried_p2}");
    assert_eq!(queried_p2["has_more"], false, "{queried_p2}");

    let lex_p2 = call_ok(
        port,
        ALPHA_READ_TOK,
        "search",
        json!({"graph": "alpha", "query": "critical", "limit": 1, "offset": 1}),
    )
    .await;
    assert_eq!(lex_p2["hits"].as_array().map(Vec::len), Some(1), "{lex_p2}");
    assert_eq!(lex_p2["has_more"], false, "{lex_p2}");

    let stats_alpha = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_stats",
        json!({"graph": "alpha"}),
    )
    .await;
    assert_eq!(stats_alpha["graph"], "alpha", "{stats_alpha}");
    assert_eq!(stats_alpha["nodes"], 3, "{stats_alpha}");
    assert_eq!(stats_alpha["edges"], 2, "{stats_alpha}");
    assert_eq!(stats_alpha["untyped_nodes"], 0, "{stats_alpha}");
    assert_eq!(stats_alpha["node_types"]["service"], 2, "{stats_alpha}");
    assert_eq!(stats_alpha["node_types"]["owner"], 1, "{stats_alpha}");
    assert_eq!(stats_alpha["edge_types"]["depends_on"], 1, "{stats_alpha}");
    assert_eq!(stats_alpha["edge_types"]["owned_by"], 1, "{stats_alpha}");

    let node_api = call_ok(
        port,
        ALPHA_READ_TOK,
        "get",
        json!({"graph": "alpha", "id": api_id}),
    )
    .await;
    assert_eq!(node_api["id"], api_id);

    let edges = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({"graph": "alpha", "kind": "edges", "type": "depends_on", "from": api_id}),
    )
    .await;
    assert_eq!(edges["edges"].as_array().map(Vec::len), Some(1), "{edges}");

    let edge_one = call_ok(
        port,
        ALPHA_READ_TOK,
        "get",
        json!({"graph": "alpha", "id": dep_edge_id, "kind": "edge"}),
    )
    .await;
    assert_eq!(edge_one["id"], dep_edge_id);

    let lex = call_ok(
        port,
        ALPHA_READ_TOK,
        "search",
        json!({"graph": "alpha", "query": "billing gateway", "limit": 5}),
    )
    .await;
    assert_eq!(lex["hits"][0]["id"], api_id, "{lex}");

    let queried = call_ok(
        port,
        ALPHA_READ_TOK,
        "list",
        json!({
            "graph": "alpha",
            "type": "service",
            "where": {"tier": "critical"},
            "order_by": "rank",
            "order": "desc",
            "limit": 10
        }),
    )
    .await;
    assert_eq!(queried["nodes"][0]["id"], api_id, "{queried}");
    assert_eq!(queried["nodes"][1]["id"], db_id, "{queried}");

    let traversed = call_ok(
        port,
        ALPHA_READ_TOK,
        "neighbors",
        json!({"graph": "alpha", "id": api_id, "direction": "outgoing", "max_hops": 2}),
    )
    .await;
    let traversed_ids: Vec<&str> = traversed["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(traversed_ids.contains(&team_id), "{traversed}");

    let erased = call_ok(
        port,
        ADMIN_TOK,
        "forget",
        json!({"graph": "alpha", "id": db_id}),
    )
    .await;
    assert_eq!(erased["erased"], true);

    let after_erase = call_err(
        port,
        ALPHA_READ_TOK,
        "get",
        json!({"graph": "alpha", "id": db_id}),
    )
    .await;
    assert_eq!(after_erase["error"]["data"]["code"], "not_found");

    let mem_written = call_ok(
        port,
        ADMIN_TOK,
        "remember",
        json!({
            "content": "Orbit deploys via Coolify.",
            "type": "decision",
            "about": "project:orbit",
            "workspace": "orbit",
            "attrs": {"host": "coolify"}
        }),
    )
    .await;
    let mem_id = mem_written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{mem_written}"))
        .to_owned();
    let mem_upd = call_ok(
        port,
        ADMIN_TOK,
        "update",
        json!({"id": mem_id, "attrs": {"env": "prod"}}),
    )
    .await;
    assert_eq!(mem_upd["results"][0]["changed"], true, "{mem_upd}");
    let mem_corr = call_ok(
        port,
        ADMIN_TOK,
        "correct",
        json!({
            "id": mem_id,
            "content": "Orbit now deploys via Fly.io.",
            "about": "project:orbit",
            "workspace": "orbit",
            "reason": "migrated hosts"
        }),
    )
    .await;
    let corr_id = mem_corr["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{mem_corr}"))
        .to_owned();
    let ent_created = call_ok(
        port,
        ADMIN_TOK,
        "entity_create",
        json!({"type": "project", "name": "orbit", "attrs": {"owner": "platform"}}),
    )
    .await;
    let ent_id = ent_created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{ent_created}"))
        .to_owned();
    let linked = call_ok(
        port,
        ADMIN_TOK,
        "link",
        json!({"from": corr_id, "type": "about", "to": ent_id}),
    )
    .await;
    assert!(linked["results"][0]["id"].is_string(), "{linked}");
    let mem_nbrs = call_ok(
        port,
        ADMIN_TOK,
        "neighbors",
        json!({"id": corr_id, "direction": "outgoing", "max_hops": 1}),
    )
    .await;
    assert!(
        mem_nbrs["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|h| h["id"] == ent_id),
        "{mem_nbrs}"
    );
    let retracted = call_ok(
        port,
        ADMIN_TOK,
        "retract",
        json!({"id": corr_id, "reason": "done"}),
    )
    .await;
    assert_eq!(retracted["results"][0]["id"], corr_id, "{retracted}");
    let closed_ent = call_ok(port, ADMIN_TOK, "entity_close", json!({"id": ent_id})).await;
    assert_eq!(closed_ent["results"][0]["closed"], true, "{closed_ent}");

    for retired in [
        "recall_run",
        "graph_apply",
        "graph_search_lexical",
        "graph_node_erase",
    ] {
        let err = call_err(port, ADMIN_TOK, retired, json!({})).await;
        assert_eq!(err["error"]["code"], -32602, "{retired}: {err}");
        assert_eq!(
            err["error"]["data"]["code"], "not_found",
            "{retired}: {err}"
        );
    }

    let deleted_beta = call_ok(port, ADMIN_TOK, "graph_delete", json!({"graph": "beta"})).await;
    assert_eq!(deleted_beta["deleted"], true);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_list_and_calls_enforce_per_graph_scopes() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "alpha", "schema": "none"}),
    )
    .await;
    call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "beta", "schema": "none"}),
    )
    .await;

    let list_default = mcp_rpc(port, Some(ALPHA_READ_TOK), "tools/list", json!({})).await;
    let names_default: Vec<&str> = list_default["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_default.is_empty(), "{list_default}");

    let list_alpha = mcp_rpc(
        port,
        Some(ALPHA_READ_TOK),
        "tools/list",
        json!({"graph": "alpha"}),
    )
    .await;
    let names_alpha: Vec<&str> = list_alpha["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_alpha.contains(&"recall"));
    assert!(names_alpha.contains(&"graph_stats"));
    assert!(names_alpha.contains(&"list"));
    assert!(names_alpha.contains(&"get"));
    assert!(names_alpha.contains(&"search"));
    assert!(names_alpha.contains(&"neighbors"));
    assert!(names_alpha.contains(&"schema_get"));
    assert!(!names_alpha.contains(&"remember"));
    assert!(!names_alpha.contains(&"batch"));
    assert!(!names_alpha.contains(&"schema_bind"));
    assert!(!names_alpha.contains(&"schema_import"));
    assert!(!names_alpha.contains(&"retract"));
    assert!(!names_alpha.contains(&"forget"));
    assert!(!names_alpha.contains(&"graph_gc"));
    assert!(!names_alpha.contains(&"graph_list"));
    assert!(!names_alpha.contains(&"recall_run"));
    assert!(!names_alpha.contains(&"graph_apply"));

    let list_beta = mcp_rpc(
        port,
        Some(ALPHA_READ_TOK),
        "tools/list",
        json!({"graph": "beta"}),
    )
    .await;
    let names_beta: Vec<&str> = list_beta["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_beta.is_empty(), "{list_beta}");

    let list_def_read = mcp_rpc(port, Some(DEFAULT_READ_TOK), "tools/list", json!({})).await;
    let names_def_read: Vec<&str> = list_def_read["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_def_read.contains(&"list"));
    assert!(names_def_read.contains(&"recall"));
    for hidden in ["batch", "remember", "graph_list"] {
        assert!(
            !names_def_read.contains(&hidden),
            "{hidden}: {names_def_read:?}"
        );
    }

    call_ok(
        port,
        ALPHA_RW_TOK,
        "remember",
        json!({
            "graph": "alpha",
            "type": "fact",
            "content": "Alpha graph uses aurora-18."
        }),
    )
    .await;
    let rec_alpha = call_ok(
        port,
        ALPHA_READ_TOK,
        "recall",
        json!({"graph": "alpha", "prompt": "aurora-18", "withMemories": true}),
    )
    .await;
    assert!(
        rec_alpha["context"]
            .as_str()
            .is_some_and(|c| c.contains("aurora-18")),
        "{rec_alpha}"
    );

    let rec_default_omitted = call_ok(
        port,
        DEFAULT_READ_TOK,
        "recall",
        json!({"prompt": "aurora-18"}),
    )
    .await;
    assert!(
        !rec_default_omitted["context"]
            .as_str()
            .unwrap_or_default()
            .contains("aurora-18"),
        "{rec_default_omitted}"
    );

    let rec_default_null = call_ok(
        port,
        DEFAULT_READ_TOK,
        "recall",
        json!({"graph": null, "prompt": "aurora-18"}),
    )
    .await;
    assert!(
        rec_default_null["context"].is_string(),
        "{rec_default_null}"
    );

    let err_recall_default = call_err(
        port,
        ALPHA_READ_TOK,
        "recall",
        json!({"prompt": "aurora-18"}),
    )
    .await;
    assert_eq!(err_recall_default["error"]["data"]["code"], "forbidden");

    let err_recall_beta = call_err(
        port,
        ALPHA_READ_TOK,
        "recall",
        json!({"graph": "beta", "prompt": "aurora-18"}),
    )
    .await;
    assert_eq!(err_recall_beta["error"]["data"]["code"], "forbidden");

    for bad_recall in [
        json!({"graph": "", "prompt": "aurora-18"}),
        json!({"graph": 123, "prompt": "aurora-18"}),
        json!({"graph": "Bad-Name!", "prompt": "aurora-18"}),
    ] {
        let bad = call_err(port, ALPHA_READ_TOK, "recall", bad_recall).await;
        assert_eq!(bad["error"]["code"], -32602, "{bad}");
    }

    let err_default = call_err(port, ALPHA_READ_TOK, "list", json!({"graph": "default"})).await;
    assert_eq!(err_default["error"]["data"]["code"], "forbidden");

    let err_beta = call_err(port, ALPHA_READ_TOK, "list", json!({"graph": "beta"})).await;
    assert_eq!(err_beta["error"]["data"]["code"], "forbidden");

    let err_write = call_err(
        port,
        ALPHA_READ_TOK,
        "batch",
        json!({"graph": "alpha", "operations": [{"op": "add_node", "type": "note", "properties": {}}]}),
    )
    .await;
    assert_eq!(err_write["error"]["data"]["code"], "forbidden");

    let err_bind = call_err(
        port,
        ALPHA_READ_TOK,
        "schema_bind",
        json!({"graph": "alpha", "schema": "none"}),
    )
    .await;
    assert_eq!(err_bind["error"]["data"]["code"], "forbidden");

    let err_erase = call_err(
        port,
        ALPHA_RW_TOK,
        "forget",
        json!({"graph": "alpha", "id": "missing"}),
    )
    .await;
    assert_eq!(err_erase["error"]["data"]["code"], "forbidden");

    let err_gc = call_err(
        port,
        ALPHA_RW_TOK,
        "graph_gc",
        json!({"graph": "alpha", "dry_run": true}),
    )
    .await;
    assert_eq!(err_gc["error"]["data"]["code"], "forbidden");

    let ok_gc = call_ok(
        port,
        ADMIN_TOK,
        "graph_gc",
        json!({"graph": "alpha", "dry_run": true}),
    )
    .await;
    assert_eq!(ok_gc["graph"], "alpha", "{ok_gc}");
    assert_eq!(ok_gc["dry_run"], true, "{ok_gc}");
    assert_eq!(ok_gc["orphan_turns_pruned"], 0, "{ok_gc}");

    let err_admin = call_err(port, ALPHA_RW_TOK, "graph_create", json!({"name": "gamma"})).await;
    assert_eq!(err_admin["error"]["data"]["code"], "forbidden");

    let bad_graph = call_err(port, ALPHA_RW_TOK, "list", json!({"graph": "Bad-Name!"})).await;
    assert_eq!(bad_graph["error"]["code"], -32602);

    let bad_id = call_err(
        port,
        ALPHA_RW_TOK,
        "get",
        json!({"graph": "alpha", "id": ".."}),
    )
    .await;
    assert_eq!(bad_id["error"]["code"], -32602);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_graph_rename_renames_graph_moves_default_and_enforces_admin() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    let created = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "alpha", "schema": "default"}),
    )
    .await;
    assert_eq!(created["name"], "alpha");
    assert_eq!(created["is_default"], false);

    let err_non_admin = call_err(
        port,
        ALPHA_RW_TOK,
        "graph_rename",
        json!({"graph": "alpha", "name": "gamma"}),
    )
    .await;
    assert_eq!(err_non_admin["error"]["data"]["code"], "forbidden");

    let err_conflict = call_err(
        port,
        ADMIN_TOK,
        "graph_rename",
        json!({"graph": "alpha", "name": "default"}),
    )
    .await;
    assert_eq!(err_conflict["error"]["data"]["code"], "conflict");

    let err_invalid = call_err(
        port,
        ADMIN_TOK,
        "graph_rename",
        json!({"graph": "alpha", "name": "Bad-Name"}),
    )
    .await;
    assert_eq!(err_invalid["error"]["code"], -32602);

    let renamed = call_ok(
        port,
        ADMIN_TOK,
        "graph_rename",
        json!({"graph": "alpha", "name": "gamma", "is_default": true}),
    )
    .await;
    assert_eq!(renamed["name"], "gamma");
    assert_eq!(renamed["is_default"], true);

    let listed = call_ok(port, ADMIN_TOK, "graph_list", json!({})).await;
    let graphs = listed["graphs"]
        .as_array()
        .unwrap_or_else(|| panic!("graphs array: {listed}"));
    let gamma = graphs
        .iter()
        .find(|g| g["name"] == "gamma")
        .unwrap_or_else(|| panic!("gamma missing: {listed}"));
    let old_default = graphs
        .iter()
        .find(|g| g["name"] == "default")
        .unwrap_or_else(|| panic!("default missing: {listed}"));
    assert_eq!(gamma["is_default"], true);
    assert_eq!(old_default["is_default"], false);

    let err_delete_gamma =
        call_err(port, ADMIN_TOK, "graph_delete", json!({"graph": "gamma"})).await;
    assert_eq!(err_delete_gamma["error"]["code"], -32602);

    let deleted_old = call_ok(port, ADMIN_TOK, "graph_delete", json!({"graph": "default"})).await;
    assert_eq!(deleted_old["deleted"], true);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_correction_stays_in_the_project_and_topic_of_the_old_memory() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.addr.port();
    let place = async |id: &str| {
        let node = call_ok(port, ADMIN_TOK, "get", json!({ "id": id })).await;
        ["workspace", "entityRef", "scope"].map(|k| node["properties"][k].clone())
    };
    let correct = async |args: Value| {
        let out = call_ok(port, ADMIN_TOK, "correct", args).await;
        out["results"][0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{out}"))
            .to_owned()
    };
    let old = call_ok(
        port,
        ADMIN_TOK,
        "remember",
        json!({"content": "The billing API listens on 8080", "workspace": "billing", "about": "service:billing-api"}),
    )
    .await;
    let old = old["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{old}"))
        .to_owned();
    let kept = [json!("billing"), json!("service:billing-api"), Value::Null];

    let new = correct(json!({"id": old, "content": "The billing API listens on port 8787"})).await;
    assert_eq!(place(&new).await, kept);
    let newer =
        correct(json!({"id": old, "content": "The billing API listens on port 9000"})).await;
    assert_eq!(place(&newer).await, kept);

    let moved = correct(
        json!({"id": newer, "content": "The shop API listens on port 9000", "workspace": "shop"}),
    )
    .await;
    assert_eq!(
        place(&moved).await,
        [json!("shop"), Value::Null, Value::Null]
    );
    let wide =
        correct(json!({"id": moved, "content": "Every API listens on port 9000", "scope": "user"}))
            .await;
    assert_eq!(
        place(&wide).await,
        [Value::Null, Value::Null, json!("user")]
    );

    let rule = call_ok(
        port,
        ADMIN_TOK,
        "remember",
        json!({"content": "Builds run on node 24", "workspace": "billing", "scope": "user"}),
    )
    .await;
    let new = correct(
        json!({"id": rule["results"][0]["id"], "content": "Builds run on node 26", "type": "fact"}),
    )
    .await;
    assert_eq!(
        place(&new).await,
        [json!("billing"), Value::Null, json!("user")]
    );
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remembered_procedure_is_recalled_at_once() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.addr.port();
    for (content, origin) in [
        ("Rotate the signing key with keyctl rotate", None),
        (
            "Restart the billing queue with queuectl kick",
            Some("inferred"),
        ),
    ] {
        let mut args = json!({"content": content, "type": "procedure"});
        if let Some(origin) = origin {
            args["origin"] = json!(origin);
        }
        call_ok(port, ADMIN_TOK, "remember", args).await;
        let found = call_ok(port, ADMIN_TOK, "recall", json!({ "prompt": content })).await;
        let text = found["context"].as_str().unwrap_or_default();
        assert_eq!(text.contains(content), origin.is_none(), "{found}");
    }
    live.stop().await;
}

async fn core_call(port: u16, name: &str, args: Value) -> Value {
    let body = mcp_rpc_at(
        port,
        "/mcp?tools=core",
        Some(ADMIN_TOK),
        "tools/call",
        json!({"name": name, "arguments": args}),
    )
    .await;
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{name}: {body}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_core_address_lists_eight_tools_that_work_as_described() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    for (target, count) in [
        ("/mcp", 26),
        ("/mcp?tools=core", 8),
        ("/mcp?tools=other", 26),
    ] {
        let out = mcp_rpc_at(port, target, Some(ADMIN_TOK), "tools/list", json!({})).await;
        let listed = out["result"]["tools"].as_array().map(Vec::len);
        assert_eq!(listed, Some(count), "{target}");
    }

    let rule = json!({
        "text": "Billing migrations run with psql",
        "type": "decision",
        "project": "billing",
        "about": "tool:postgres"
    });
    let saved = core_call(port, "remember", rule.clone()).await;
    let old = saved["results"][0]["id"].clone();
    let again = core_call(port, "remember", rule).await;
    assert_eq!(again["results"][0]["kind"], "deduplicated", "{again}");
    assert_eq!(again["results"][0]["kept_id"], old);
    core_call(port, "remember", json!({"text": "The shop opens at nine"})).await;

    let text = "Billing migrations run with sqlx";
    let fixed = core_call(port, "correct", json!({"id": old, "text": text})).await;
    let new = fixed["results"][0]["id"].clone();
    let got = core_call(port, "get", json!({"id": new})).await;
    assert_eq!(got["content"], text);
    assert_eq!(got["type"], "decision");
    assert_eq!(got["properties"]["workspace"], "billing");
    assert_eq!(got["properties"]["entityRef"], "tool:postgres");
    let linked = got["linked"].as_array().cloned().unwrap_or_default();
    assert!(
        linked.iter().any(|l| l["link"] == "corrects"
            && l["to"] == old
            && l["text"] == "Billing migrations run with psql"),
        "{linked:?}"
    );
    assert!(
        linked
            .iter()
            .any(|l| l["link"] == "about" && l["type"] == "tool"),
        "{linked:?}"
    );

    let listed = core_call(port, "list", json!({})).await;
    let texts: Vec<&str> = listed["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["content"].as_str())
        .collect();
    assert_eq!(texts, [text, "The shop opens at nine"], "{listed}");
    let plain = call_ok(port, ADMIN_TOK, "list", json!({"workspace": "billing"})).await;
    let project = core_call(port, "list", json!({"project": "billing"})).await;
    assert_eq!(plain["nodes"], project["nodes"]);

    let found = core_call(port, "search", json!({"query": "sqlx"})).await;
    assert_eq!(found["hits"][0]["id"], new);
    let recalled = core_call(
        port,
        "recall",
        json!({"query": "how do billing migrations run", "project": "billing"}),
    )
    .await;
    let id = format!("id:{}", new.as_str().unwrap_or_default());
    let context = recalled["context"].as_str().unwrap_or_default();
    assert!(context.contains(&id), "{recalled}");
    let hops = core_call(port, "neighbors", json!({"id": new})).await;
    assert!(hops["hits"].is_array(), "{hops}");

    core_call(port, "forget", json!({"id": new})).await;
    let gone = call_err(port, ADMIN_TOK, "get", json!({"id": new})).await;
    assert_eq!(gone["error"]["data"]["code"], "not_found");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_memory_stays_in_its_space_when_it_is_corrected_or_merged() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();
    let save = async |text: &str, tags: Value| {
        let out = core_call(port, "remember", json!({"text": text, "tags": tags})).await;
        out["results"][0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{out}"))
            .to_owned()
    };
    let tags = async |id: &Value| {
        let node = core_call(port, "get", json!({ "id": id })).await;
        node["properties"]["tags"].clone()
    };

    let old = save("The office opens at eight", json!(["space:a", "office"])).await;
    let fixed = core_call(
        port,
        "correct",
        json!({"id": old, "text": "The office opens at nine"}),
    )
    .await;
    let new = &fixed["results"][0]["id"];
    assert_eq!(tags(new).await, json!(["space:a"]), "{fixed}");

    for (end, space) in [
        (".", "space:a"),
        ("!", "space:b"),
        (";", "space:a"),
        ("", "space:b"),
    ] {
        save(
            &format!("The team moves to Berlin on Monday{end}"),
            json!([space]),
        )
        .await;
    }
    let host = format!("127.0.0.1:{port}");
    let spec = json!({
        "method": "POST",
        "target": "/v1/internal/graphs/default/consolidate",
        "headers": [
            ["Host", "{host}"],
            ["Content-Type", "application/json"],
            ["Authorization", format!("Bearer {ADMIN_TOK}")]
        ],
        "body": "{}",
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let report: Value = serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report["duplicateClustersMerged"], 2, "{report}");

    let recalled = call_ok(
        port,
        ADMIN_TOK,
        "recall",
        json!({"prompt": "when does the team move to Berlin", "withMemories": true}),
    )
    .await;
    let mut spaces: Vec<&Value> = recalled["memories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["content"]
                .as_str()
                .is_some_and(|text| text.contains("Berlin"))
        })
        .map(|m| &m["tags"])
        .collect();
    spaces.sort_by_key(|tags| tags.to_string());
    assert_eq!(
        spaces,
        [&json!(["space:a"]), &json!(["space:b"])],
        "{recalled}"
    );
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_text_is_remembered_in_two_spaces() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();
    let save = async |space: &str| {
        let args = json!({"text": "Invoices go out on the last Friday", "tags": [space]});
        core_call(port, "remember", args).await["results"][0].clone()
    };
    let (a, b) = (save("space:a").await, save("space:b").await);
    for (first, space) in [(&a, "space:a"), (&b, "space:b")] {
        assert_eq!(first["kind"], "written", "{first}");
        let node = core_call(port, "get", json!({"id": first["id"]})).await;
        assert_eq!(node["properties"]["tags"], json!([space]));
        let again = save(space).await;
        assert_eq!(again["kind"], "deduplicated", "{again}");
        assert_eq!(again["kept_id"], first["id"]);
    }
    let found = core_call(port, "recall", json!({"query": "when do invoices go out"})).await;
    let text = found["context"].as_str().unwrap_or_default();
    for saved in [&a, &b] {
        let id = saved["id"].as_str().unwrap_or_default();
        assert!(text.contains(&format!("id:{id}")), "{found}");
    }
    live.stop().await;
}
