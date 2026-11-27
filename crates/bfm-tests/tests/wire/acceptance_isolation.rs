//! END-3497 acceptance suite: two graphs, two custom ontologies, no leaks.
//!
//! Covers all five mission exit checks end to end over the HTTP API:
//! 1. Two graphs (`alpha`, `beta`) on two custom ontologies with token auth and
//!    per-graph tokens: zero cross-graph leaks across queries, ID lookups,
//!    caches (projection, row, ontology), vectors, recall log, ingest log,
//!    activity, stats, metrics, and backups.
//! 2. Reads at revision `R` (`?revision=R`) remain stable across an in-place
//!    property update, an alias merge, a vector search, and an ontology change.
//! 3. Erased content (`DELETE /v1/graphs/{graph}/nodes/{id}`) is absent at
//!    every revision `0..=erased_rev` and leaves a tombstone.
//! 4. A credential in a direct write (`POST /v1/graphs/{graph}/mutate` or
//!    `POST /v1/memories`) is refused and never sent to the embedding endpoint.
//! 5. A store migrated from v6 passes recall equality on the default profile.

#![recursion_limit = "256"]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bfm_core::access::token_hash;
use bfm_core::compat::Env;
use bfm_core::entity_alias::{build_alias_table, parse_alias_entries};
use bfm_core::graph::store::GraphStore;
use bfm_core::namespaces::NAMESPACE;
use bfm_core::search::port::SearchHit;
use bfm_core::source::MapSource;
use bfm_core::types::{MemoryFile, MemoryFrontmatter};
use bfm_core::vocab::Vocabulary;
use bfm_memory::recall::{RecallDeps, RecallRequest, RecallResult, cap_of, recall, seed_width};
use bfm_memory::service::{RecallOverrides, graph_options_of, recall_settings};
use bfm_server::boot::{BootOpts, Booted, boot};
use bfm_service::backup::bundle::create_bundle;
use bfm_service::backup::list_snapshots;
use bfm_service::backup::side::Side;
use bfm_service::config::{Config, parse_config};
use bfm_service::embeddings::Embeddings;
use bfm_service::entity_alias::read_alias_table_for_namespaces;
use bfm_service::profile::{compile, default_profile};
use bfm_service::service::{ArmedSearch, arm_one, snapshot};
use bfm_store::backup::{FsSink, SharedSink};
use bfm_store::postgres::{Graphs, PostgresOptions, open_postgres_storage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, bind_state_store};
use bfm_store::schema::{
    CREATE_SCHEMA_VERSION_TABLE, INSERT_SCHEMA_VERSION, VERSION_1_STATEMENTS, VERSION_2_STATEMENTS,
    VERSION_3_STATEMENTS, VERSION_4_STATEMENTS, VERSION_5_STATEMENTS, VERSION_6_STATEMENTS,
};
use bfm_store::testing::{database_url, url_in};
use bfm_store::vectors::AnyVectorStore;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::recall_bench::{HashEmbeddings, hash_vector};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const ADMIN_TOK: &str = "adm-9f1e2d3c4b5a69788796a5b4c3d2e1f0a1b2c3d4";
const ALPHA_TOK: &str = "alp-1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";
const BETA_TOK: &str = "bet-4d3c2b1a0f9e8d7c6b5a4938271605f4e3d2c1b0";

async fn start_with_env(mut extra: Value, env: Env) -> (Booted, TempDir) {
    let dir = temp_dir("acceptance-");
    extra["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
    extra["storage_driver"] = json!("postgres");
    extra["database_url"] = Value::String(dir.database_url());
    if extra.get("embedding_driver").is_none() {
        extra["embedding_driver"] = json!("none");
    }
    extra["listen_address"] = json!("127.0.0.1");
    let cfg = parse_config(&extra, &env, "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(env),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

fn token_auth_config() -> Value {
    json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "svc_alpha", "kind": "service", "name": "Alpha Service"},
            {"id": "svc_beta", "kind": "service", "name": "Beta Service"}
        ],
        "tokens": [
            {
                "id": "t-admin",
                "user": "admin",
                "hash": token_hash(ADMIN_TOK),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "ontology-admin", "erase"]}
            },
            {
                "id": "t-alpha",
                "user": "svc_alpha",
                "hash": token_hash(ALPHA_TOK),
                "catalog": [],
                "grants": {
                    "alpha": ["read", "write", "lifecycle", "ontology-admin", "erase"],
                    "onto_alpha": ["read"]
                }
            },
            {
                "id": "t-beta",
                "user": "svc_beta",
                "hash": token_hash(BETA_TOK),
                "catalog": [],
                "grants": {
                    "beta": ["read", "write", "lifecycle", "ontology-admin", "erase"],
                    "onto_beta": ["read"]
                }
            }
        ]
    })
}

async fn req(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (u16, Value, Parsed) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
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

fn node_ids(v: &Value) -> Vec<String> {
    v["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("expected nodes array: {v}"))
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_owned))
        .collect()
}

fn hit_ids(v: &Value) -> Vec<String> {
    v["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("expected hits array: {v}"))
        .iter()
        .filter_map(|h| h["id"].as_str().map(str::to_owned))
        .collect()
}

fn collect_files_text(dir: &Path) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push_str(&String::from_utf8_lossy(&bytes));
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    walk(dir, &mut out);
    out
}

async fn read_http_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&chunk[..n]);
        let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..split]).to_lowercase();
        let len = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if buf.len() >= split + 4 + len {
            return buf[split + 4..split + 4 + len].to_vec();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_graphs_two_ontologies_no_leaks() {
    let env = Env::from([("BFM_METRICS_LISTEN".to_owned(), "127.0.0.1:0".to_owned())]);
    let (live, dir) = start_with_env(token_auth_config(), env).await;
    let port = live.port();
    let metrics_port = live
        .metrics_addr
        .unwrap_or_else(|| panic!("metrics listener must be active"))
        .port();

    // 1. Create two custom ontology graphs (metamodel) and import distinct schemas.
    for onto in ["onto_alpha", "onto_beta"] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": onto, "ontology": "metamodel"})),
            Some(ADMIN_TOK),
        )
        .await;
        assert_eq!(st, 201, "{onto}: {v}");
    }

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_alpha/ontology/import",
        Some(&json!({
            "name": "onto_alpha",
            "node_types": [
                {
                    "name": "researcher",
                    "description": "Researcher in alpha",
                    "properties": [
                        {"name": "full_name", "value_type": "string", "required": true},
                        {"name": "specialty", "value_type": "string", "required": false}
                    ]
                },
                {
                    "name": "paper",
                    "description": "Publication in alpha",
                    "properties": [
                        {"name": "title", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {"name": "authored", "domain": ["researcher"], "range": ["paper"], "weight": 0.9}
            ]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "onto_alpha import: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_beta/ontology/import",
        Some(&json!({
            "name": "onto_beta",
            "node_types": [
                {
                    "name": "service",
                    "description": "Production service in beta",
                    "properties": [
                        {"name": "service_name", "value_type": "string", "required": true},
                        {"name": "tier", "value_type": "string", "required": false}
                    ]
                },
                {
                    "name": "incident",
                    "description": "Operational incident in beta",
                    "properties": [
                        {"name": "summary", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {"name": "impacted_by", "domain": ["service"], "range": ["incident"], "weight": 0.85}
            ]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "onto_beta import: {v}");

    // 2. Create graphs `alpha` and `beta` pinned to their respective custom ontologies.
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": {"graph": "onto_alpha", "revision": 1}})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "create alpha: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "beta", "ontology": {"graph": "onto_beta", "revision": 1}})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "create beta: {v}");

    // 3. Per-graph token enforcement: alpha token cannot touch beta or default logs, and vice versa.
    for (method, path) in [
        ("GET", "/v1/graphs/beta"),
        ("GET", "/v1/graphs/beta/nodes"),
        ("GET", "/v1/graphs/beta/ontology"),
        ("GET", "/v1/recalls"),
        ("GET", "/v1/ingest-log"),
        ("GET", "/v1/activity"),
        ("GET", "/v1/ingest-queue/stats"),
    ] {
        let (st, _, _) = req(port, method, path, None, Some(ALPHA_TOK)).await;
        assert_eq!(st, 403, "alpha token must be denied on {method} {path}");
    }
    for (method, path) in [
        ("GET", "/v1/graphs/alpha"),
        ("GET", "/v1/graphs/alpha/nodes"),
        ("GET", "/v1/graphs/alpha/ontology"),
    ] {
        let (st, _, _) = req(port, method, path, None, Some(BETA_TOK)).await;
        assert_eq!(st, 403, "beta token must be denied on {method} {path}");
    }

    // 4. Ontology isolation (including compiled ontology cache): cross-ontology types are refused.
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [{"op": "add_node", "type": "service", "properties": {"service_name": "wrong"}}]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 400, "alpha must reject beta's node type");

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/mutate",
        Some(&json!({
            "operations": [{"op": "add_node", "type": "researcher", "properties": {"full_name": "wrong"}}]
        })),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 400, "beta must reject alpha's node type");

    let (st, alpha_onto, _) =
        req(port, "GET", "/v1/graphs/alpha/ontology", None, Some(ALPHA_TOK)).await;
    assert_eq!(st, 200, "{alpha_onto}");
    assert!(alpha_onto.to_string().contains("researcher"));
    assert!(!alpha_onto.to_string().contains("incident"));

    let (st, beta_onto, _) =
        req(port, "GET", "/v1/graphs/beta/ontology", None, Some(BETA_TOK)).await;
    assert_eq!(st, 200, "{beta_onto}");
    assert!(beta_onto.to_string().contains("service"));
    assert!(!beta_onto.to_string().contains("researcher"));

    // 5. Seed distinct nodes, edges, memories, vectors, projections, aliases, and source turns.
    let (st, m_alpha, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "r1",
                    "type": "researcher",
                    "properties": {"full_name": "Dr. Alpha Zebra", "specialty": "ALPHAZEBRA SHARED_SENTINEL"}
                },
                {
                    "op": "add_node",
                    "ref_id": "p1",
                    "type": "paper",
                    "properties": {"title": "ALPHAZEBRA Paper"}
                },
                {
                    "op": "add_edge",
                    "type": "authored",
                    "from": "r1",
                    "to": "p1"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "ALPHAZEBRA telemetry for SHARED_SENTINEL"
                }
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "alpha mutate: {m_alpha}");
    let alpha_n1 = m_alpha["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let alpha_n2 = m_alpha["results"][1]["id"].as_str().unwrap_or("").to_owned();
    let alpha_e1 = m_alpha["results"][2]["id"].as_str().unwrap_or("").to_owned();
    let alpha_mem = m_alpha["results"][3]["id"].as_str().unwrap_or("").to_owned();

    let (st, m_beta, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "service",
                    "properties": {"service_name": "Beta Quartz API", "tier": "BETAQUARTZ SHARED_SENTINEL"}
                },
                {
                    "op": "add_node",
                    "ref_id": "i1",
                    "type": "incident",
                    "properties": {"summary": "BETAQUARTZ Outage"}
                },
                {
                    "op": "add_edge",
                    "type": "impacted_by",
                    "from": "s1",
                    "to": "i1"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "BETAQUARTZ runbook for SHARED_SENTINEL"
                }
            ]
        })),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "beta mutate: {m_beta}");
    let beta_n1 = m_beta["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let beta_n2 = m_beta["results"][1]["id"].as_str().unwrap_or("").to_owned();
    let beta_e1 = m_beta["results"][2]["id"].as_str().unwrap_or("").to_owned();
    let beta_mem = m_beta["results"][3]["id"].as_str().unwrap_or("").to_owned();

    // Put identical vectors into the same space name on both graphs.
    for (graph, id, tok) in [
        ("alpha", &alpha_n1, ALPHA_TOK),
        ("beta", &beta_n1, BETA_TOK),
    ] {
        let (st, v, _) = req(
            port,
            "PUT",
            &format!("/v1/graphs/{graph}/nodes/{id}/vectors"),
            Some(&json!({
                "space": {"id": "shared_3d", "model": "test-embed", "dimensions": 3, "revision": "1"},
                "vector": [1.0, 0.0, 0.0]
            })),
            Some(tok),
        )
        .await;
        assert_eq!(st, 200, "{graph} vector put: {v}");
    }

    // Create projections with the same projection ID on both graphs.
    let (st, v, _) = req(
        port,
        "PUT",
        "/v1/graphs/alpha/projections/main_view",
        Some(&json!({"definition": {"node_types": ["researcher", "paper"], "edge_types": {"authored": 1.0}}})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 201, "alpha projection: {v}");

    let (st, v, _) = req(
        port,
        "PUT",
        "/v1/graphs/beta/projections/main_view",
        Some(&json!({"definition": {"node_types": ["service", "incident"], "edge_types": {"impacted_by": 1.0}}})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 201, "beta projection: {v}");

    // Record distinct aliases and source turns in each graph.
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/aliases",
        Some(&json!({"entries": [{"from": "alpha_nick", "to": "Dr. Alpha Zebra", "verdict": "same"}]})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "alpha alias: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/aliases",
        Some(&json!({"entries": [{"from": "beta_nick", "to": "Beta Quartz API", "verdict": "same"}]})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "beta alias: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/source-turns",
        Some(&json!({"id": "turn_alpha_1", "session_key": "sess_a", "role": "user", "text": "ALPHAZEBRA turn"})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "alpha source turn: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/source-turns",
        Some(&json!({"id": "turn_beta_1", "session_key": "sess_b", "role": "user", "text": "BETAQUARTZ turn"})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "beta source turn: {v}");

    // 6. Verify queries: POST /query, POST /search/lexical, POST /vectors/search.
    let (st, qa, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/query",
        Some(&json!({"limit": 50})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{qa}");
    let qa_ids = node_ids(&qa);
    assert!(qa_ids.contains(&alpha_n1));
    assert!(qa_ids.contains(&alpha_n2));
    assert!(!qa_ids.contains(&beta_n1));
    assert!(!qa_ids.contains(&beta_n2));
    assert!(!qa.to_string().contains("BETAQUARTZ"));

    let (st, qb, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/query",
        Some(&json!({"limit": 50})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{qb}");
    let qb_ids = node_ids(&qb);
    assert!(qb_ids.contains(&beta_n1));
    assert!(qb_ids.contains(&beta_n2));
    assert!(!qb_ids.contains(&alpha_n1));
    assert!(!qb_ids.contains(&alpha_n2));
    assert!(!qb.to_string().contains("ALPHAZEBRA"));

    // Lexical search on shared term and cross-canary terms.
    let (st, la, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "SHARED_SENTINEL", "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{la}");
    let la_ids = hit_ids(&la);
    assert!(la_ids.contains(&alpha_mem) || la_ids.contains(&alpha_n1), "{la}");
    assert!(!la_ids.contains(&beta_mem) && !la_ids.contains(&beta_n1), "{la}");

    let (st, la_cross, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "BETAQUARTZ", "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{la_cross}");
    assert!(hit_ids(&la_cross).is_empty(), "alpha lexical leaked beta: {la_cross}");

    let (st, lb, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/search/lexical",
        Some(&json!({"text": "SHARED_SENTINEL", "limit": 20})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{lb}");
    let lb_ids = hit_ids(&lb);
    assert!(lb_ids.contains(&beta_mem) || lb_ids.contains(&beta_n1), "{lb}");
    assert!(!lb_ids.contains(&alpha_mem) && !lb_ids.contains(&alpha_n1), "{lb}");

    let (st, lb_cross, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/search/lexical",
        Some(&json!({"text": "ALPHAZEBRA", "limit": 20})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{lb_cross}");
    assert!(hit_ids(&lb_cross).is_empty(), "beta lexical leaked alpha: {lb_cross}");

    // Vector search in shared_3d.
    let (st, va, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"space": "shared_3d", "vector": [1.0, 0.0, 0.0], "limit": 10})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{va}");
    assert_eq!(hit_ids(&va), vec![alpha_n1.clone()]);

    let (st, vb, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/vectors/search",
        Some(&json!({"space": "shared_3d", "vector": [1.0, 0.0, 0.0], "limit": 10})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{vb}");
    assert_eq!(hit_ids(&vb), vec![beta_n1.clone()]);

    // 7. ID lookups across graphs (even with admin token) must return 404.
    for path in [
        format!("/v1/graphs/alpha/nodes/{beta_n1}"),
        format!("/v1/graphs/alpha/nodes/{beta_mem}"),
        format!("/v1/graphs/alpha/edges/{beta_e1}"),
        format!("/v1/graphs/beta/nodes/{alpha_n1}"),
        format!("/v1/graphs/beta/nodes/{alpha_mem}"),
        format!("/v1/graphs/beta/edges/{alpha_e1}"),
    ] {
        let (st, _, _) = req(port, "GET", &path, None, Some(ADMIN_TOK)).await;
        assert_eq!(st, 404, "cross-graph lookup {path} must return 404");
    }

    // 8. Caches: projection cache, row cache, and ontology cache.
    // Hit projection resolve twice per graph to exercise both miss and warm-cache paths.
    for _ in 0..2 {
        let (st, pa, _) = req(
            port,
            "GET",
            "/v1/graphs/alpha/projections/main_view/resolve",
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "alpha projection resolve: {pa}");
        let pa_s = pa.to_string();
        assert!(pa_s.contains(&alpha_n1), "{pa_s}");
        assert!(!pa_s.contains(&beta_n1), "alpha projection cache leaked beta: {pa_s}");

        let (st, pb, _) = req(
            port,
            "GET",
            "/v1/graphs/beta/projections/main_view/resolve",
            None,
            Some(BETA_TOK),
        )
        .await;
        assert_eq!(st, 200, "beta projection resolve: {pb}");
        let pb_s = pb.to_string();
        assert!(pb_s.contains(&beta_n1), "{pb_s}");
        assert!(!pb_s.contains(&alpha_n1), "beta projection cache leaked alpha: {pb_s}");
    }

    // Warm row cache via repeated GETs and verify no cross-graph contamination.
    for _ in 0..2 {
        let (st, na, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/alpha/nodes/{alpha_n1}"),
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "{na}");
        assert_eq!(na["properties"]["full_name"], "Dr. Alpha Zebra");

        let (st, nb, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/beta/nodes/{beta_n1}"),
            None,
            Some(BETA_TOK),
        )
        .await;
        assert_eq!(st, 200, "{nb}");
        assert_eq!(nb["properties"]["service_name"], "Beta Quartz API");
    }

    // Re-check ontology cache isolation on a subsequent write.
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({"operations": [{"op": "add_node", "type": "incident", "properties": {"summary": "nope"}}]})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 400, "alpha ontology cache must still reject beta types");

    // 9. Aliases, source turns, recall log, ingest log, activity, and stats.
    let (st, al_a, _) = req(port, "GET", "/v1/graphs/alpha/aliases", None, Some(ALPHA_TOK)).await;
    assert_eq!(st, 200, "{al_a}");
    assert!(al_a.to_string().contains("alpha_nick"));
    assert!(!al_a.to_string().contains("beta_nick"));

    let (st, al_b, _) = req(port, "GET", "/v1/graphs/beta/aliases", None, Some(BETA_TOK)).await;
    assert_eq!(st, 200, "{al_b}");
    assert!(al_b.to_string().contains("beta_nick"));
    assert!(!al_b.to_string().contains("alpha_nick"));

    let (st, st_a, _) =
        req(port, "GET", "/v1/graphs/alpha/source-turns?ids=turn_alpha_1,turn_beta_1", None, Some(ALPHA_TOK)).await;
    assert_eq!(st, 200, "{st_a}");
    assert!(st_a["turns"].to_string().contains("turn_alpha_1"), "{st_a}");
    assert!(!st_a["turns"].to_string().contains("turn_beta_1"), "{st_a}");
    assert!(st_a["missing"].to_string().contains("turn_beta_1"), "{st_a}");

    let (st, st_b, _) =
        req(port, "GET", "/v1/graphs/beta/source-turns?ids=turn_alpha_1,turn_beta_1", None, Some(BETA_TOK)).await;
    assert_eq!(st, 200, "{st_b}");
    assert!(st_b["turns"].to_string().contains("turn_beta_1"), "{st_b}");
    assert!(!st_b["turns"].to_string().contains("turn_alpha_1"), "{st_b}");
    assert!(st_b["missing"].to_string().contains("turn_alpha_1"), "{st_b}");

    // Trigger a recall on default and inspect recall log, ingest log, activity, and queue stats.
    let (st, rec, _) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "SHARED_SENTINEL"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "default recall: {rec}");
    assert!(!rec.to_string().contains("ALPHAZEBRA"));
    assert!(!rec.to_string().contains("BETAQUARTZ"));

    for path in [
        "/v1/recalls",
        "/v1/ingest-log",
        "/v1/activity",
        "/v1/ingest-queue/stats",
    ] {
        let (st, body, _) = req(port, "GET", path, None, Some(ADMIN_TOK)).await;
        assert_eq!(st, 200, "{path}: {body}");
        let text = body.to_string();
        assert!(!text.contains(&alpha_n1), "{path} leaked alpha node id: {text}");
        assert!(!text.contains(&beta_n1), "{path} leaked beta node id: {text}");
        assert!(!text.contains(&alpha_mem), "{path} leaked alpha mem id: {text}");
        assert!(!text.contains(&beta_mem), "{path} leaked beta mem id: {text}");
    }

    // Graph stats / metadata isolation: mutating alpha advances only alpha's revision.
    let (st, beta_before, _) = req(port, "GET", "/v1/graphs/beta", None, Some(BETA_TOK)).await;
    assert_eq!(st, 200, "{beta_before}");
    let beta_rev_before = beta_before["revision"].as_i64().unwrap_or(-1);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [{"op": "add_node", "type": "paper", "properties": {"title": "Second Alpha Paper"}}]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);

    let (st, beta_after, _) = req(port, "GET", "/v1/graphs/beta", None, Some(BETA_TOK)).await;
    assert_eq!(st, 200, "{beta_after}");
    assert_eq!(beta_after["revision"].as_i64(), Some(beta_rev_before));

    // 10. Metrics: no row content or token secrets leak into /metrics.
    let host = format!("127.0.0.1:{metrics_port}");
    let spec = json!({
        "method": "GET",
        "target": "/metrics",
        "headers": [["Host", "{host}"]]
    });
    let metrics_resp = parse(&exchange(metrics_port, wire(&spec, &host)).await, &host);
    assert_eq!(metrics_resp.status, 200, "metrics: {}", metrics_resp.body);
    assert!(!metrics_resp.body.contains("ALPHAZEBRA"));
    assert!(!metrics_resp.body.contains("BETAQUARTZ"));
    assert!(!metrics_resp.body.contains(ADMIN_TOK));
    assert!(!metrics_resp.body.contains(ALPHA_TOK));
    assert!(!metrics_resp.body.contains(BETA_TOK));

    // 11. Backups: per-graph schema backups are strictly isolated and contain no cross-graph data.
    let graphs = Graphs::new(dir.store().clone());
    let alpha_store = graphs
        .open_graph("alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("alpha graph store missing"));
    let beta_store = graphs
        .open_graph("beta")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("beta graph store missing"));

    let alpha_backup_dir = dir.path().join("backup-alpha");
    let beta_backup_dir = dir.path().join("backup-beta");
    let alpha_sink: SharedSink = Arc::new(FsSink::new(alpha_backup_dir.clone()));
    let beta_sink: SharedSink = Arc::new(FsSink::new(beta_backup_dir.clone()));

    let alpha_side = Side::postgres("alpha", &dir.database_url(), Some(alpha_store.schema()))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let alpha_mems = alpha_side.memories().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        alpha_mems.iter().any(|m| m.content.contains("ALPHAZEBRA")),
        "alpha backup side missing alpha memory"
    );
    assert!(
        alpha_mems.iter().all(|m| !m.content.contains("BETAQUARTZ")),
        "alpha backup side leaked beta memory"
    );
    create_bundle("postgres", &alpha_side, None, &alpha_sink, 1_780_000_001_000.0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    alpha_side.close().await;

    let beta_side = Side::postgres("beta", &dir.database_url(), Some(beta_store.schema()))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let beta_mems = beta_side.memories().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        beta_mems.iter().any(|m| m.content.contains("BETAQUARTZ")),
        "beta backup side missing beta memory"
    );
    assert!(
        beta_mems.iter().all(|m| !m.content.contains("ALPHAZEBRA")),
        "beta backup side leaked alpha memory"
    );
    create_bundle("postgres", &beta_side, None, &beta_sink, 1_780_000_002_000.0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    beta_side.close().await;

    let default_backup_dir = dir.path().join("backup-default");
    let default_sink: SharedSink = Arc::new(FsSink::new(default_backup_dir.clone()));
    let default_side = Side::postgres("default", &dir.database_url(), None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    create_bundle("postgres", &default_side, None, &default_sink, 1_780_000_003_000.0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    default_side.close().await;

    let alpha_dump = collect_files_text(&alpha_backup_dir);
    let beta_dump = collect_files_text(&beta_backup_dir);
    let default_dump = collect_files_text(&default_backup_dir);

    assert!(!alpha_dump.contains("BETAQUARTZ"), "alpha backup leaked beta content");
    assert!(!alpha_dump.contains(&beta_n1), "alpha backup leaked beta node id");
    assert!(!alpha_dump.contains(ADMIN_TOK) && !alpha_dump.contains(ALPHA_TOK));

    assert!(!beta_dump.contains("ALPHAZEBRA"), "beta backup leaked alpha content");
    assert!(!beta_dump.contains(&alpha_n1), "beta backup leaked alpha node id");
    assert!(!beta_dump.contains(ADMIN_TOK) && !beta_dump.contains(BETA_TOK));

    assert!(!default_dump.contains("ALPHAZEBRA"), "default backup leaked alpha content");
    assert!(!default_dump.contains("BETAQUARTZ"), "default backup leaked beta content");
    assert!(!default_dump.contains(ADMIN_TOK) && !default_dump.contains(ALPHA_TOK) && !default_dump.contains(BETA_TOK));

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_at_revision_is_stable_across_updates_alias_merge_vector_search_and_ontology_change() {
    let (live, _dir) = start_with_env(token_auth_config(), Env::new()).await;
    let port = live.port();

    // Create custom ontology graph `onto_hist` and import rev 1.
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_hist", "ontology": "metamodel"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_hist/ontology/import",
        Some(&json!({
            "name": "onto_hist",
            "node_types": [
                {
                    "name": "person",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true},
                        {"name": "role", "value_type": "string", "required": false}
                    ]
                },
                {
                    "name": "team",
                    "properties": [
                        {"name": "title", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {"name": "member_of", "domain": ["person"], "range": ["team"], "weight": 0.9}
            ]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "{v}");

    // Create graph `alpha` pinned to `onto_hist` rev 1.
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": {"graph": "onto_hist", "revision": 1}})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    // Seed revision R.
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "p1",
                    "type": "person",
                    "properties": {"name": "Ada", "role": "engineer"}
                },
                {
                    "op": "add_node",
                    "ref_id": "t1",
                    "type": "team",
                    "properties": {"title": "Core"}
                },
                {
                    "op": "add_edge",
                    "type": "member_of",
                    "from": "p1",
                    "to": "t1"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "Ada works as an engineer on Core"
                }
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let rev_r = m1["revision"].as_i64().unwrap_or(0);
    assert!(rev_r >= 1);
    let p1_id = m1["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let e1_id = m1["results"][2]["id"].as_str().unwrap_or("").to_owned();

    // Capture baseline reads at revision R.
    let (st, base_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{p1_id}?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{base_node}");
    assert_eq!(base_node["properties"]["name"], "Ada");
    assert_eq!(base_node["properties"]["role"], "engineer");

    let (st, base_edge, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/edges/{e1_id}?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{base_edge}");

    let (st, base_nodes, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{base_nodes}");

    let (st, base_query, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/query",
        Some(&json!({"type": "person", "revision": rev_r, "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{base_query}");

    let (st, base_lex, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "engineer", "revision": rev_r, "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{base_lex}");

    // 1. In-place property update.
    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "set_node",
                    "id": p1_id,
                    "type": "person",
                    "properties": {"name": "Ada Lovelace", "role": "principal"}
                },
                {
                    "op": "add_node",
                    "type": "person",
                    "properties": {"name": "Grace", "role": "architect"}
                }
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{m2}");
    assert!(m2["revision"].as_i64().unwrap_or(0) > rev_r);

    // 2. Alias merge.
    let (st, al, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/aliases",
        Some(&json!({
            "entries": [
                {"from": "Ada", "to": "Ada Lovelace", "verdict": "same", "reason": "full name merge"}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{al}");

    // 3. Vector attach + vector search.
    let (st, pv, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/alpha/nodes/{p1_id}/vectors"),
        Some(&json!({
            "space": {"id": "hist_3d", "model": "test-embed", "dimensions": 3, "revision": "1"},
            "vector": [1.0, 0.0, 0.0]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{pv}");

    let (st, vs, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"space": "hist_3d", "vector": [1.0, 0.0, 0.0], "revision": rev_r, "limit": 5})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{vs}");
    assert_eq!(hit_ids(&vs), vec![p1_id.clone()]);

    // 4. Ontology change on `onto_hist` (adds new property and new node type).
    let (st, ov2, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_hist/ontology/import",
        Some(&json!({
            "name": "onto_hist",
            "node_types": [
                {
                    "name": "person",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true},
                        {"name": "role", "value_type": "string", "required": false},
                        {"name": "level", "value_type": "string", "required": false}
                    ]
                },
                {
                    "name": "team",
                    "properties": [
                        {"name": "title", "value_type": "string", "required": true}
                    ]
                },
                {
                    "name": "department",
                    "properties": [
                        {"name": "dept_name", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {"name": "member_of", "domain": ["person"], "range": ["team"], "weight": 0.9}
            ]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "{ov2}");

    // Verify all reads at revision R are bit-for-bit identical to baseline.
    let (st, after_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{p1_id}?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_node, base_node, "node at revision R drifted");

    let (st, after_edge, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/edges/{e1_id}?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_edge, base_edge, "edge at revision R drifted");

    let (st, after_nodes, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes?revision={rev_r}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_nodes, base_nodes, "node list at revision R drifted");

    let (st, after_query, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/query",
        Some(&json!({"type": "person", "revision": rev_r, "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_query, base_query, "query at revision R drifted");

    let (st, after_lex, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "engineer", "revision": rev_r, "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_lex, base_lex, "lexical search at revision R drifted");

    // Current read reflects the in-place update.
    let (st, cur_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{p1_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{cur_node}");
    assert_eq!(cur_node["properties"]["name"], "Ada Lovelace");
    assert_eq!(cur_node["properties"]["role"], "principal");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn erased_content_is_absent_at_every_revision_and_tombstone_recorded() {
    let (live, dir) = start_with_env(token_auth_config(), Env::new()).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": "none"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    // Revision 1: create target node + survivor node.
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"body": "ERASE_TARGET_V1"}},
                {"op": "add_node", "type": "note", "properties": {"body": "SURVIVOR_KEEP"}}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let target_id = m1["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let keep_id = m1["results"][1]["id"].as_str().unwrap_or("").to_owned();

    // Revision 2 & 3: update target node twice so multiple historical versions exist.
    for ver in ["ERASE_TARGET_V2", "ERASE_TARGET_V3"] {
        let (st, m, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/mutate",
            Some(&json!({
                "operations": [
                    {"op": "set_node", "id": target_id, "type": "note", "properties": {"body": ver}}
                ]
            })),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "{m}");
    }

    // Attach a vector to the target node.
    let (st, pv, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/alpha/nodes/{target_id}/vectors"),
        Some(&json!({
            "space": {"id": "erase_3d", "model": "test-embed", "dimensions": 3, "revision": "1"},
            "vector": [1.0, 0.0, 0.0]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{pv}");

    // Erase the node.
    let (st, er, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/alpha/nodes/{target_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{er}");
    assert_eq!(er["erased"], true);

    let (st, meta, _) = req(port, "GET", "/v1/graphs/alpha", None, Some(ALPHA_TOK)).await;
    assert_eq!(st, 200, "{meta}");
    let erased_rev = meta["revision"].as_i64().unwrap_or(0);
    assert!(erased_rev >= 4, "expected erased_rev >= 4, got {erased_rev}");

    // Check every revision 0..=erased_rev: erased node and content must be absent everywhere.
    for rev in 0..=erased_rev {
        let (st, _, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/alpha/nodes/{target_id}?revision={rev}"),
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 404, "erased node reappeared at revision {rev}");

        let (st, list, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/alpha/nodes?revision={rev}"),
            None,
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "list at rev {rev}: {list}");
        assert!(!list.to_string().contains(&target_id), "list leaked target_id at rev {rev}");
        assert!(!list.to_string().contains("ERASE_TARGET"), "list leaked content at rev {rev}");

        let (st, q, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/query",
            Some(&json!({"revision": rev, "limit": 50})),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "query at rev {rev}: {q}");
        assert!(!node_ids(&q).contains(&target_id), "query leaked target_id at rev {rev}");

        let (st, lex, _) = req(
            port,
            "POST",
            "/v1/graphs/alpha/search/lexical",
            Some(&json!({"text": "ERASE_TARGET", "revision": rev, "limit": 20})),
            Some(ALPHA_TOK),
        )
        .await;
        assert_eq!(st, 200, "lexical at rev {rev}: {lex}");
        assert!(hit_ids(&lex).is_empty(), "lexical leaked erased content at rev {rev}: {lex}");
    }

    // Vector search must also return 0 hits for the erased node.
    let (st, vs, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"space": "erase_3d", "vector": [1.0, 0.0, 0.0], "limit": 10})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{vs}");
    assert!(!hit_ids(&vs).contains(&target_id), "vector search leaked erased node: {vs}");

    // Survivor node is untouched.
    let (st, keep, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{keep_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{keep}");
    assert_eq!(keep["properties"]["body"], "SURVIVOR_KEEP");

    // Tombstone is recorded in `node_tombstones`.
    let graphs = Graphs::new(dir.store().clone());
    let alpha_store = graphs
        .open_graph("alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("alpha graph store missing"));
    let tomb = alpha_store
        .storage()
        .tombstone(&target_id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let tomb_rev = tomb.unwrap_or_else(|| panic!("tombstone must be recorded for erased node"));
    assert!(
        tomb_rev >= 1 && tomb_rev <= erased_rev,
        "tombstone revision {tomb_rev} out of expected range 1..={erased_rev}"
    );

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_in_direct_write_refused_and_never_sent_to_embedding_endpoint() {
    // Mock OpenAI-compatible embedding server that counts every incoming HTTP request.
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let provider_port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .port();
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let provider = {
        let embed_calls = Arc::clone(&embed_calls);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let embed_calls = Arc::clone(&embed_calls);
                tokio::spawn(async move {
                    let body = read_http_body(&mut sock).await;
                    embed_calls.fetch_add(1, Ordering::SeqCst);
                    let req_val: Value =
                        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                    let count = req_val["input"].as_array().map_or(1, Vec::len);
                    let data: Vec<Value> = (0..count)
                        .map(|i| json!({"index": i, "embedding": [1.0, 0.0, 0.0]}))
                        .collect();
                    let resp_body = json!({
                        "data": data,
                        "usage": {"prompt_tokens": 1, "total_tokens": 1}
                    })
                    .to_string();
                    let http = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(http.as_bytes()).await;
                });
            }
        })
    };

    let mut cfg = token_auth_config();
    cfg["embedding_driver"] = json!("openai-compatible");
    cfg["embedding_base_url"] = json!(format!("http://127.0.0.1:{provider_port}/v1"));
    cfg["embedding_api_key"] = json!("test-only");
    cfg["embedding_model"] = json!("m-embed");
    cfg["embedding_dimensions"] = json!(3);
    cfg["embedding_timeout_ms"] = json!(5000);

    let (live, _dir) = start_with_env(cfg, Env::new()).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "ontology": "none"})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let openai_key = "sk-proj-1234567890abcdefghijklmnop";
    let github_pat = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    let aws_key = "AKIAIOSFODNN7EXAMPLE";

    // 1. Credential in POST /v1/graphs/alpha/mutate (write op) -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "write", "category": "fact", "content": format!("prod key is {openai_key}")}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 400, "mutate write with credential must be refused: {resp}");

    // 2. Credential in POST /v1/graphs/alpha/mutate (add_node op properties) -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"secret": format!("token {github_pat}")}}
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 400, "mutate add_node with credential must be refused: {resp}");

    // 3. Credential in POST /v1/graphs/default/mutate write -> refused.
    let (st, resp, _) = req(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "category": "fact",
                "content": format!("aws access key {aws_key} for staging")
            }]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 400, "POST /v1/graphs/default/mutate write with credential must be refused: {resp}");

    // Mock embedding endpoint must have received ZERO requests for all refused writes.
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        0,
        "credential must never be sent to the embedding endpoint"
    );

    // Sanity check: a clean write succeeds and a clean text vector search reaches the mock embedder.
    let (st, ok_resp, _) = req(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "category": "fact",
                "content": "clean deployment note without any secrets"
            }]
        })),
        Some(ADMIN_TOK),
    )
    .await;
    assert!(st == 200 || st == 201, "clean write must succeed: {st} {ok_resp}");
    let (st, vs_resp, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/vectors/search",
        Some(&json!({"text": "clean deployment note", "limit": 5})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "clean vector search must succeed: {vs_resp}");
    assert!(
        embed_calls.load(Ordering::SeqCst) >= 1,
        "mock embedding server must be reachable on clean requests"
    );

    live.stop().await;
    provider.abort();
}

// --- Criterion 5: v6 migrated store passes recall equality on the default profile ---

const V6_AT: &str = "2026-06-15T03:00:00.000Z";
const V6_MODEL: &str = "text-embedding-3-small";
const V6_DIMS: i32 = 1536;
const V6_NOW_MS: f64 = 1_781_492_400_000.0;

async fn create_v6_store(
    url: &str,
    schema: &str,
) -> (Vec<MemoryFile>, String, Vec<(String, Vec<f32>)>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "create schema {schema}; set search_path to {schema}, public"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_1_STATEMENTS {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let identity = "00000000-0000-4000-8000-000000003497";
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_2_STATEMENTS
        .iter()
        .chain(&VERSION_3_STATEMENTS)
        .chain(&VERSION_4_STATEMENTS)
        .chain(&VERSION_5_STATEMENTS)
        .chain(&VERSION_6_STATEMENTS)
    {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    let raw_memories = vec![
        (
            "mem-1",
            json!({
                "id": "mem-1",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "helios corp",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.9,
                "accessCount": 4,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 2, "firstSeen": V6_AT, "lastSeen": V6_AT},
                "supersededBy": "mem-2"
            }),
            "Helios Corp ran PostgreSQL 15 before the cluster upgrade.",
        ),
        (
            "mem-2",
            json!({
                "id": "mem-2",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "Helios",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.95,
                "accessCount": 7,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 3, "firstSeen": V6_AT, "lastSeen": V6_AT}
            }),
            "Helios upgraded its primary database to PostgreSQL 17.",
        ),
        (
            "mem-3",
            json!({
                "id": "mem-3",
                "namespace": "default",
                "category": "decision",
                "source": "test",
                "entityRef": "Orion Gateway",
                "threadId": "thread-1",
                "created": V6_AT,
                "updated": V6_AT,
                "status": "active",
                "confidence": 0.85,
                "accessCount": 1,
                "lastAccessed": V6_AT,
                "recurrence": {"count": 1, "firstSeen": V6_AT, "lastSeen": V6_AT}
            }),
            "Orion Gateway connects to Helios over mutual TLS.",
        ),
    ];

    let mut files = Vec::new();
    let mut vecs = Vec::new();
    for (id, fm, content) in &raw_memories {
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, $3)",
                &[id, &fm.to_string(), content],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let entries = fm.as_object().cloned().unwrap_or_default();
        files.push(MemoryFile {
            locator: format!("postgres:{identity}:{id}"),
            frontmatter: MemoryFrontmatter::from_entries(entries),
            content: (*content).to_owned(),
        });
        let v: Vec<f32> = hash_vector(content, V6_DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        vecs.push(((*id).to_owned(), v));
    }

    let alias_log = concat!(
        r#"{"from":"helios corp","to":"Helios","verdict":"same","at":"2026-06-15T03:00:00.000Z","reason":"alias"}"#,
        "\n"
    );
    client
        .execute(
            "insert into stream_entries(key, body) values ('default/aliases.jsonl', convert_to($1, 'UTF8'))",
            &[&alias_log],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let has_vector = client
        .batch_execute("create extension if not exists vector schema public")
        .await
        .is_ok();
    let (mode, col_ty, cast) = if has_vector {
        ("native", "public.vector", "$4::real[]::public.vector")
    } else {
        ("portable", "real[]", "$4::real[]")
    };
    client
        .batch_execute(&format!(
            "create table if not exists vector_schema_version (singleton boolean primary key default true check (singleton), version integer not null, mode text not null, revision bigint not null default 0); \
             create table if not exists vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
             create table if not exists vectors (namespace text not null, space_id text not null references vector_spaces, hash text not null, memory_id text not null, embedding {col_ty} not null, primary key (namespace, space_id, hash)); \
             insert into vector_schema_version(singleton, version, mode) values (true, 1, '{mode}')"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let space_id = bfm_service::embeddings::make_space(V6_MODEL, f64::from(V6_DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    client
        .execute(
            "insert into vector_spaces(space_id, model, dimensions, revision) values ($1, $2, $3, null)",
            &[&space_id, &V6_MODEL, &V6_DIMS],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for (id, v) in &vecs {
        let hash = bfm_core::content_hash::compute_hash(id);
        client
            .execute(
                &format!(
                    "insert into vectors(namespace, space_id, hash, memory_id, embedding) values ('default', $1, $2, $3, {cast})"
                ),
                &[&space_id, &hash, id, v],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    drop(client);
    let _ = handle.await;
    (files, alias_log.to_owned(), vecs)
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += f64::from(x) * f64::from(y);
        na += f64::from(x) * f64::from(x);
        nb += f64::from(y) * f64::from(y);
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

async fn connect_schema(
    url: &str,
    schema: &str,
) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let task = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("set search_path to {schema}, public"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (client, task)
}

async fn recall_v6_baseline(
    url: &str,
    schema: &str,
    vocab: &Vocabulary,
    files: &[MemoryFile],
    alias_log: &str,
    vecs: &[(String, Vec<f32>)],
    queries: &[&str],
) -> Vec<RecallResult> {
    let aliases = build_alias_table(&parse_alias_entries(alias_log));
    let mut snap = MapSource::new();
    for f in files {
        snap.push(f.clone());
    }
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);
    let namespaces = vec![NAMESPACE.to_owned()];
    let (client, task) = connect_schema(url, schema).await;
    let mode: String = client
        .query_one("select mode from vector_schema_version where singleton", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    let space_id = bfm_service::embeddings::make_space(V6_MODEL, f64::from(V6_DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    let sw = seed_width(limit, settings.budget_tokens as i64).max(0) as usize;

    let mut out = Vec::new();
    for prompt in queries {
        let qv: Vec<f32> = hash_vector(prompt, V6_DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        let hits: Vec<SearchHit> = if mode == "native" {
            let rows = client
                .query(
                    "select memory_id, (1 - (embedding operator(public.<=>) $1::real[]::public.vector))::float8 from vectors where namespace = 'default' and space_id = $2 order by embedding operator(public.<=>) $1::real[]::public.vector, memory_id limit $3",
                    &[&qv, &space_id, &(sw as i64)],
                )
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            rows.iter()
                .map(|r| SearchHit {
                    id: r.get(0),
                    score: r.get(1),
                })
                .collect()
        } else {
            let mut h: Vec<SearchHit> = vecs
                .iter()
                .map(|(id, v)| SearchHit {
                    id: id.clone(),
                    score: cosine(&qv, v),
                })
                .collect();
            h.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
            h.truncate(sw);
            h
        };
        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut vec_hits = std::collections::HashMap::new();
        vec_hits.insert((*prompt).to_owned(), Ok(hits));
        let mut search = ArmedSearch::new(&snap, vec_hits);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: V6_NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    drop(client);
    let _ = task.await;
    out
}

async fn recall_v7_migrated(
    vocab: &Vocabulary,
    data_dir: &Path,
    storage: &bfm_store::postgres::PostgresStorage,
    queries: &[&str],
) -> Vec<RecallResult> {
    let emb_impl = HashEmbeddings::new(V6_MODEL, V6_DIMS as u32).unwrap_or_else(|e| panic!("{e}"));
    let emb: &dyn Embeddings = &emb_impl;
    let namespaces = vec![NAMESPACE.to_owned()];
    let snap = snapshot(storage, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table_for_namespaces(data_dir, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);

    let mut out = Vec::new();
    for prompt in queries {
        let vectors = arm_one(
            data_dir,
            Some(emb),
            prompt,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: V6_NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn v6_migrated_store_passes_recall_equality_on_default_profile() {
    let base_url = database_url();
    let schema = format!(
        "test_accept_v6_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let tmp = temp_dir("accept-v6-");
    let data_dir = tmp.path().join("data");
    let backup_dir = tmp.path().join("backups");
    std::fs::create_dir_all(&data_dir).unwrap_or_else(|e| panic!("{e}"));

    let (files, alias_log, vecs) = create_v6_store(&base_url, &schema).await;
    let vocab = compile(default_profile()).unwrap_or_else(|e| panic!("{e}"));
    let queries = ["Helios PostgreSQL", "Orion Gateway TLS", "Helios"];
    let before =
        recall_v6_baseline(&base_url, &schema, &vocab, &files, &alias_log, &vecs, &queries).await;

    // Boot a real BFM HTTP server against the v6 schema so boot performs
    // automatic backup, SQL migration to v7, alias import, and materialization.
    let schema_url = url_in(&schema);
    let raw_cfg = json!({
        "data_dir": data_dir.to_string_lossy(),
        "backup_dir": backup_dir.to_string_lossy(),
        "storage_driver": "postgres",
        "database_url": schema_url,
        "embedding_driver": "none",
        "listen_address": "127.0.0.1"
    });
    let cfg: Config =
        parse_config(&raw_cfg, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let port = live.port();

    // Automatic pre-migration backup must exist.
    let sink: SharedSink = Arc::new(FsSink::new(backup_dir.clone()));
    let snaps = list_snapshots(&sink)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(snaps.len(), 1, "automatic v6 pre-migration backup must exist");

    // HTTP recall endpoint serves the migrated default graph cleanly.
    let (st, http_recall, _) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "Helios PostgreSQL"})),
        None,
    )
    .await;
    assert_eq!(st, 200, "migrated HTTP recall failed: {http_recall}");
    assert!(
        http_recall["context"]
            .as_str()
            .unwrap_or("")
            .contains("PostgreSQL 17"),
        "migrated HTTP recall missing expected memory: {http_recall}"
    );

    live.stop().await;

    // Verify exact recall equality on the default profile against the v6 baseline.
    let store = open_postgres_storage(PostgresOptions {
        url: base_url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let vectors = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _binding = bind_state_store(
        &data_dir,
        AnyStateStore::Postgres(store.state()),
        Some(AnyVectorStore::Postgres(vectors)),
    );
    let storage = store.storage();
    let after = recall_v7_migrated(&vocab, &data_dir, &storage, &queries).await;
    assert_eq!(after.len(), before.len());
    for (i, (b, a)) in before.iter().zip(after.iter()).enumerate() {
        assert_eq!(a.context, b.context, "query {i} context differs");
        assert_eq!(
            a.included_memories, b.included_memories,
            "query {i} included_memories differ"
        );
        assert_eq!(a.truncated, b.truncated, "query {i} truncated differs");
        assert_eq!(a.omitted, b.omitted, "query {i} omitted differs");
        assert_eq!(a.degraded, b.degraded, "query {i} degraded differs");
    }

    drop(_binding);
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    // Clean up test schema.
    let (client, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("drop schema {schema} cascade"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = handle.await;
}
