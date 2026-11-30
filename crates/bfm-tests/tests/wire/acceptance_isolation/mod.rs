//! END-3497 acceptance suite: two graphs, two custom ontologies, no leaks.
//!
//! Covers the mission exit checks end to end over the HTTP API:
//! 1. Two graphs (`alpha`, `beta`) on two custom ontologies with token auth and
//!    per-graph tokens: zero cross-graph leaks across queries, ID lookups,
//!    caches (projection, row, ontology), vectors, and stats.
//! 2. Reads at revision `R` (`?revision=R`) remain stable across an in-place
//!    property update, a vector search, and an ontology change.
//! 3. Erased content (`DELETE /v1/graphs/{graph}/nodes/{id}`) is absent at
//!    every revision `0..=erased_rev` and leaves a tombstone.

#![recursion_limit = "256"]

use bfm_engine::core::access::token_hash;
use bfm_engine::core::compat::Env;
use bfm_engine::server::boot::{BootOpts, Booted, boot};
use bfm_engine::service::config::parse_config;
use bfm_engine::store::postgres::Graphs;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

const ADMIN_TOK: &str = "adm-9f1e2d3c4b5a69788796a5b4c3d2e1f0a1b2c3d4";
const ALPHA_TOK: &str = "alp-1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";
const BETA_TOK: &str = "bet-4d3c2b1a0f9e8d7c6b5a4938271605f4e3d2c1b0";

async fn start_with_env(mut extra: Value, env: Env) -> (Booted, TempDir) {
    let dir = temp_dir("acceptance-");
    extra["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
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

#[tokio::test(flavor = "multi_thread")]
async fn two_graphs_two_ontologies_no_leaks() {
    let (live, _dir) = start_with_env(token_auth_config(), Env::new()).await;
    let port = live.port();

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

    let (st, alpha_onto, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha/ontology",
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{alpha_onto}");
    assert!(alpha_onto.to_string().contains("researcher"));
    assert!(!alpha_onto.to_string().contains("incident"));

    let (st, beta_onto, _) = req(
        port,
        "GET",
        "/v1/graphs/beta/ontology",
        None,
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{beta_onto}");
    assert!(beta_onto.to_string().contains("service"));
    assert!(!beta_onto.to_string().contains("researcher"));

    // 5. Seed distinct nodes, edges, memories, vectors, and projections.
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
    let alpha_n1 = m_alpha["results"][0]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let alpha_n2 = m_alpha["results"][1]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let alpha_e1 = m_alpha["results"][2]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let alpha_mem = m_alpha["results"][3]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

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
    assert!(
        la_ids.contains(&alpha_mem) || la_ids.contains(&alpha_n1),
        "{la}"
    );
    assert!(
        !la_ids.contains(&beta_mem) && !la_ids.contains(&beta_n1),
        "{la}"
    );

    let (st, la_cross, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "BETAQUARTZ", "limit": 20})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{la_cross}");
    assert!(
        hit_ids(&la_cross).is_empty(),
        "alpha lexical leaked beta: {la_cross}"
    );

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
    assert!(
        lb_ids.contains(&beta_mem) || lb_ids.contains(&beta_n1),
        "{lb}"
    );
    assert!(
        !lb_ids.contains(&alpha_mem) && !lb_ids.contains(&alpha_n1),
        "{lb}"
    );

    let (st, lb_cross, _) = req(
        port,
        "POST",
        "/v1/graphs/beta/search/lexical",
        Some(&json!({"text": "ALPHAZEBRA", "limit": 20})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{lb_cross}");
    assert!(
        hit_ids(&lb_cross).is_empty(),
        "beta lexical leaked alpha: {lb_cross}"
    );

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
        assert!(
            !pa_s.contains(&beta_n1),
            "alpha projection cache leaked beta: {pa_s}"
        );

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
        assert!(
            !pb_s.contains(&alpha_n1),
            "beta projection cache leaked alpha: {pb_s}"
        );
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

    // 9. Recall log, activity, and stats.
    // A recall on default sees neither graph.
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

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_at_revision_is_stable_across_updates_vector_search_and_ontology_change() {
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
        Some(
            &json!({"space": "hist_3d", "vector": [1.0, 0.0, 0.0], "revision": rev_r, "limit": 5}),
        ),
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

mod upgrade_and_erase;
