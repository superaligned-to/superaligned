#![recursion_limit = "256"]

use std::sync::{Arc, Mutex};

use bfm_engine::core::access::token_hash;
use bfm_engine::core::compat::{Env, env_of};
use bfm_engine::server::boot::{BootOpts, Booted, boot};
use bfm_engine::service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

const ADMIN_TOK: &str = "adm-mcp-11111111111111111111111111111111";
const ALPHA_RW_TOK: &str = "arw-mcp-22222222222222222222222222222222";
const ALPHA_READ_TOK: &str = "ard-mcp-33333333333333333333333333333333";
const DEFAULT_READ_TOK: &str = "drd-mcp-44444444444444444444444444444444";

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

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
                "grants": {"*": ["read", "write", "lifecycle", "ontology-admin", "erase"]},
                "revoked": false
            },
            {
                "id": "bob-alpha-rw",
                "user": "bob",
                "hash": token_hash(ALPHA_RW_TOK),
                "catalog": [],
                "grants": {"alpha": ["read", "write", "ontology-admin"]},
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
            env: Some(Env::new()),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

async fn mcp_rpc(port: u16, token: Option<&str>, method: &str, params: Value) -> Value {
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
        "target": "/mcp",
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

    // 1. Graphs: create ontology graph + data graph, list, inspect.
    let created_onto = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "onto_svc", "ontology": "metamodel"}),
    )
    .await;
    assert_eq!(created_onto["name"], "onto_svc");

    let imported = call_ok(
        port,
        ADMIN_TOK,
        "graph_ontology_import",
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

    let onto_json = call_ok(
        port,
        ADMIN_TOK,
        "graph_ontology_get",
        json!({"graph": "onto_svc"}),
    )
    .await;
    assert_eq!(onto_json["node_types"].as_array().map(Vec::len), Some(2));

    let created_alpha = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "alpha", "ontology": {"graph": "onto_svc", "revision": 1}}),
    )
    .await;
    assert_eq!(created_alpha["ontology"]["mode"], "pinned");

    let created_beta = call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "beta", "ontology": "none"}),
    )
    .await;
    assert_eq!(created_beta["name"], "beta");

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

    // 2. Apply batch & node/edge reads & vectors on `alpha`.
    let applied = call_ok(
        port,
        ALPHA_RW_TOK,
        "graph_apply",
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
        "graph_nodes_list",
        json!({"graph": "alpha", "type": "service"}),
    )
    .await;
    assert_eq!(nodes["nodes"].as_array().map(Vec::len), Some(2), "{nodes}");

    let node_api = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_node_get",
        json!({"graph": "alpha", "id": api_id}),
    )
    .await;
    assert_eq!(node_api["id"], api_id);

    let edges = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_edges_list",
        json!({"graph": "alpha", "type": "depends_on", "from": api_id}),
    )
    .await;
    assert_eq!(edges["edges"].as_array().map(Vec::len), Some(1), "{edges}");

    let edge_one = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_edge_get",
        json!({"graph": "alpha", "id": dep_edge_id}),
    )
    .await;
    assert_eq!(edge_one["id"], dep_edge_id);

    let lex = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_search_lexical",
        json!({"graph": "alpha", "text": "billing gateway", "limit": 5}),
    )
    .await;
    assert_eq!(lex["hits"][0]["id"], api_id, "{lex}");

    let queried = call_ok(
        port,
        ALPHA_READ_TOK,
        "graph_query",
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
        "graph_traverse",
        json!({"graph": "alpha", "seeds": [api_id], "direction": "outgoing", "max_hops": 2}),
    )
    .await;
    let traversed_ids: Vec<&str> = traversed["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(traversed_ids.contains(&team_id), "{traversed}");

    // 4. Erase node and delete graph.
    let erased = call_ok(
        port,
        ADMIN_TOK,
        "graph_node_erase",
        json!({"graph": "alpha", "id": db_id}),
    )
    .await;
    assert_eq!(erased["erased"], true);

    let after_erase = call_err(
        port,
        ALPHA_READ_TOK,
        "graph_node_get",
        json!({"graph": "alpha", "id": db_id}),
    )
    .await;
    assert_eq!(after_erase["error"]["data"]["code"], "not_found");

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
        json!({"name": "alpha", "ontology": "none"}),
    )
    .await;
    call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "beta", "ontology": "none"}),
    )
    .await;

    // An `alpha`-only read token calling tools/list without a graph sees no default-graph or other-graph tools.
    let list_default = mcp_rpc(port, Some(ALPHA_READ_TOK), "tools/list", json!({})).await;
    let names_default: Vec<&str> = list_default["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_default.is_empty(), "{list_default}");

    // With params.graph = "alpha", only `read` tools on `alpha` appear (no default-graph memory tools, no write/erase/ontology-admin/admin).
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
    assert!(names_alpha.contains(&"recall_run"));
    assert!(names_alpha.contains(&"graph_nodes_list"));
    assert!(names_alpha.contains(&"graph_search_lexical"));
    assert!(names_alpha.contains(&"graph_traverse"));
    assert!(!names_alpha.contains(&"memory_list"));
    assert!(!names_alpha.contains(&"graph_apply"));
    assert!(!names_alpha.contains(&"graph_ontology_import"));
    assert!(!names_alpha.contains(&"graph_node_erase"));
    assert!(!names_alpha.contains(&"graph_list"));

    // With params.graph = "beta", alpha-read has no grant on `beta`.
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

    // Default read token sees default-profile read tools and graph read tools, not write or admin.
    let list_def_read = mcp_rpc(port, Some(DEFAULT_READ_TOK), "tools/list", json!({})).await;
    let names_def_read: Vec<&str> = list_def_read["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names_def_read.contains(&"graph_nodes_list"));
    assert!(names_def_read.contains(&"recall_run"));
    for hidden in ["graph_apply", "graph_list"] {
        assert!(
            !names_def_read.contains(&hidden),
            "{hidden}: {names_def_read:?}"
        );
    }

    // Cross-graph calls are forbidden.
    call_ok(
        port,
        ALPHA_RW_TOK,
        "graph_apply",
        json!({
            "graph": "alpha",
            "operations": [{"op": "write", "category": "fact", "content": "Alpha graph uses aurora-18."}]
        }),
    )
    .await;
    let rec_alpha = call_ok(
        port,
        ALPHA_READ_TOK,
        "recall_run",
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
        "recall_run",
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
        "recall_run",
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
        "recall_run",
        json!({"prompt": "aurora-18"}),
    )
    .await;
    assert_eq!(err_recall_default["error"]["data"]["code"], "forbidden");

    let err_recall_beta = call_err(
        port,
        ALPHA_READ_TOK,
        "recall_run",
        json!({"graph": "beta", "prompt": "aurora-18"}),
    )
    .await;
    assert_eq!(err_recall_beta["error"]["data"]["code"], "forbidden");

    for bad_recall in [
        json!({"graph": "", "prompt": "aurora-18"}),
        json!({"graph": 123, "prompt": "aurora-18"}),
        json!({"graph": "Bad-Name!", "prompt": "aurora-18"}),
    ] {
        let bad = call_err(port, ALPHA_READ_TOK, "recall_run", bad_recall).await;
        assert_eq!(bad["error"]["code"], -32602, "{bad}");
    }

    let err_default = call_err(
        port,
        ALPHA_READ_TOK,
        "graph_nodes_list",
        json!({"graph": "default"}),
    )
    .await;
    assert_eq!(err_default["error"]["data"]["code"], "forbidden");

    let err_beta = call_err(
        port,
        ALPHA_READ_TOK,
        "graph_nodes_list",
        json!({"graph": "beta"}),
    )
    .await;
    assert_eq!(err_beta["error"]["data"]["code"], "forbidden");

    let err_write = call_err(
        port,
        ALPHA_READ_TOK,
        "graph_apply",
        json!({"graph": "alpha", "operations": [{"op": "add_node", "type": "note", "properties": {}}]}),
    )
    .await;
    assert_eq!(err_write["error"]["data"]["code"], "forbidden");

    let err_erase = call_err(
        port,
        ALPHA_RW_TOK,
        "graph_node_erase",
        json!({"graph": "alpha", "id": "missing"}),
    )
    .await;
    assert_eq!(err_erase["error"]["data"]["code"], "forbidden");

    let err_admin = call_err(port, ALPHA_RW_TOK, "graph_create", json!({"name": "gamma"})).await;
    assert_eq!(err_admin["error"]["data"]["code"], "forbidden");

    // Invalid graph name and dot-segment id yield JSON-RPC invalid_request (-32602).
    let bad_graph = call_err(
        port,
        ALPHA_RW_TOK,
        "graph_nodes_list",
        json!({"graph": "Bad-Name!"}),
    )
    .await;
    assert_eq!(bad_graph["error"]["code"], -32602);

    let bad_id = call_err(
        port,
        ALPHA_RW_TOK,
        "graph_node_get",
        json!({"graph": "alpha", "id": ".."}),
    )
    .await;
    assert_eq!(bad_id["error"]["code"], -32602);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_bridge_carries_token_and_respects_scopes_end_to_end() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    call_ok(
        port,
        ADMIN_TOK,
        "graph_create",
        json!({"name": "alpha", "ontology": "none"}),
    )
    .await;

    let home = temp_dir("mcp-bridge-home-");
    let state_dir = home.path().join(".superaligned");
    std::fs::create_dir_all(&state_dir).unwrap_or_else(|e| panic!("{e}"));
    let harness_toml =
        format!("version = 2\nurl = \"http://127.0.0.1:{port}\"\ntoken = \"{ALPHA_RW_TOK}\"\n");
    std::fs::write(state_dir.join("harness.toml"), harness_toml).unwrap_or_else(|e| panic!("{e}"));

    let stdin_lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "graph_apply",
            "arguments": {
                "graph": "alpha",
                "operations": [{
                    "op": "add_node",
                    "type": "note",
                    "content": "bridge bearer token works",
                    "properties": {"title": "hello"}
                }]
            }
        }})
        .to_string(),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "graph_nodes_list",
            "arguments": {"graph": "default"}
        }})
        .to_string(),
    ]
    .join("\n")
        + "\n";

    let out = SharedBuf::default();
    let mut err = Vec::new();
    let code = superaligned_cli::mcp_bridge::run(
        stdin_lines.as_bytes(),
        out.clone(),
        &mut err,
        &Env::new(),
        &home.path().to_string_lossy(),
    )
    .await;
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));

    let text =
        String::from_utf8_lossy(&out.0.lock().unwrap_or_else(|e| panic!("{e}"))).into_owned();
    let mut replies: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    replies.sort_by_key(|v| v["id"].as_i64().unwrap_or(0));
    assert_eq!(replies.len(), 2, "{text}");
    assert!(replies[0].get("error").is_none(), "{}", replies[0]);
    assert_eq!(
        replies[1]["error"]["data"]["code"], "forbidden",
        "{}",
        replies[1]
    );

    // Override token with an unknown token via BFM_TOKEN -> server returns 401.
    let bad_env = env_of([("BFM_TOKEN", "bad-token")]);
    let probe =
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list", "params": {}}).to_string() + "\n";
    let bad_out = SharedBuf::default();
    let mut bad_err = Vec::new();
    let bad_code = superaligned_cli::mcp_bridge::run(
        probe.as_bytes(),
        bad_out.clone(),
        &mut bad_err,
        &bad_env,
        &home.path().to_string_lossy(),
    )
    .await;
    assert_eq!(bad_code, 0);
    let bad_text =
        String::from_utf8_lossy(&bad_out.0.lock().unwrap_or_else(|e| panic!("{e}"))).into_owned();
    assert!(bad_text.contains("401"), "{bad_text}");

    live.stop().await;
}
