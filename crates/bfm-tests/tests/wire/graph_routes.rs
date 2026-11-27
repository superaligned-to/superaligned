#![recursion_limit = "256"]

use bfm_core::access::token_hash;
use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, Booted, boot};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("graph-routes-");
    extra["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
    extra["storage_driver"] = json!("postgres");
    extra["database_url"] = Value::String(dir.database_url());
    if extra.get("embedding_driver").is_none() {
        extra["embedding_driver"] = json!("none");
    }
    extra["listen_address"] = json!("127.0.0.1");
    let cfg = parse_config(&extra, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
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

async fn req_raw(
    port: u16,
    method: &str,
    target: &str,
    content_type: &str,
    body: &str,
    token: Option<&str>,
) -> (u16, Value, Parsed) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![
        json!(["Host", "{host}"]),
        json!(["Content-Type", content_type]),
    ];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    let spec = json!({
        "method": method,
        "target": target,
        "headers": headers,
        "body": body,
    });
    let parsed = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let val = serde_json::from_str(&parsed.body).unwrap_or(Value::Null);
    (parsed.status, val, parsed)
}

#[tokio::test(flavor = "multi_thread")]
async fn graph_crud_ontology_mutate_temporal_vectors_and_erase() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    // 1. Create an ontology graph (metamodel)
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_app", "ontology": "metamodel"})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["name"], "onto_app");
    assert_eq!(v["ontology"]["mode"], "metamodel");

    // Duplicate graph returns 409
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_app", "ontology": "metamodel"})),
        None,
    )
    .await;
    assert_eq!(st, 409);

    // Invalid graph name returns 400
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "Bad-Name!", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // 2. Import ontology as JSON
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_app/ontology/import",
        Some(&json!({
            "name": "onto_app",
            "node_types": [
                {
                    "name": "person",
                    "description": "A person",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true}
                    ]
                },
                {
                    "name": "project",
                    "description": "A project",
                    "properties": [
                        {"name": "title", "value_type": "string", "required": true}
                    ]
                }
            ],
            "edge_types": [
                {
                    "name": "works_on",
                    "domain": ["person"],
                    "range": ["project"],
                    "weight": 0.8
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["graph"], "onto_app");
    assert_eq!(v["node_types"], 2);
    assert_eq!(v["edge_types"], 1);

    // Export ontology as JSON and TOML
    let (st, doc_json, _) = req(port, "GET", "/v1/graphs/onto_app/ontology", None, None).await;
    assert_eq!(st, 200, "{doc_json}");
    assert_eq!(doc_json["node_types"].as_array().map(Vec::len), Some(2));
    assert_eq!(doc_json["edge_types"].as_array().map(Vec::len), Some(1));

    let (st, _, raw_toml) = req(
        port,
        "GET",
        "/v1/graphs/onto_app/ontology?format=toml",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{}", raw_toml.body);
    assert!(
        raw_toml.body.contains("[[entity_types]]"),
        "{}",
        raw_toml.body
    );
    assert!(raw_toml.body.contains("works_on"), "{}", raw_toml.body);

    // Re-import via raw application/toml body
    let (st, v, _) = req_raw(
        port,
        "POST",
        "/v1/graphs/onto_app/ontology/import",
        "application/toml",
        &raw_toml.body,
        None,
    )
    .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["node_types"], 2);

    // 3. Create a data graph pinned to onto_app revision 1 (which has required properties)
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "team_graph", "ontology": {"graph": "onto_app", "revision": 1}})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["ontology"]["mode"], "pinned");
    assert_eq!(v["ontology"]["graph"], "onto_app");
    assert_eq!(v["ontology"]["revision"], 1);

    // List graphs includes default, onto_app, team_graph
    let (st, list, _) = req(port, "GET", "/v1/graphs", None, None).await;
    assert_eq!(st, 200, "{list}");
    let names: Vec<&str> = list["graphs"]
        .as_array()
        .unwrap_or_else(|| panic!("graphs array"))
        .iter()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert!(names.contains(&"default"));
    assert!(names.contains(&"onto_app"));
    assert!(names.contains(&"team_graph"));

    // Ontology validation rejects unknown node type
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "alien", "properties": {"name": "Zorg"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // Ontology validation rejects missing required property
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "person", "properties": {}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // 4. Atomic mutation batch with ref_id, valid_at/invalid_at, and idempotency_key
    let batch = json!({
        "idempotency_key": "batch-1",
        "operations": [
            {
                "op": "add_node",
                "ref_id": "p1",
                "type": "person",
                "properties": {"name": "Ada"},
                "valid_at": "2025-01-01T00:00:00Z",
                "invalid_at": "2026-01-01T00:00:00Z"
            },
            {
                "op": "add_node",
                "ref_id": "pr1",
                "type": "project",
                "properties": {"title": "Engine"},
                "valid_at": "2025-01-01T00:00:00Z"
            },
            {
                "op": "add_edge",
                "type": "works_on",
                "from": "p1",
                "to": "pr1",
                "valid_at": "2025-02-01T00:00:00Z",
                "invalid_at": "2025-12-01T00:00:00Z"
            }
        ]
    });
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/mutate",
        Some(&batch),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    assert_eq!(m1["idempotent_replay"], false);
    let rev1 = m1["revision"].as_i64().unwrap_or(0);
    assert!(rev1 >= 1, "{m1}");
    let p1_id = m1["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let pr1_id = m1["results"][1]["id"].as_str().unwrap_or("").to_owned();
    let e1_id = m1["results"][2]["id"].as_str().unwrap_or("").to_owned();
    assert!(!p1_id.is_empty());
    assert!(!pr1_id.is_empty());
    assert!(!e1_id.is_empty());

    // Idempotent replay returns same results without advancing revision
    let (st, m1_replay, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/mutate",
        Some(&batch),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1_replay}");
    assert_eq!(m1_replay["idempotent_replay"], true);
    assert_eq!(m1_replay["revision"], rev1);

    // 5. Update node in a second revision so we can test ?revision=<rev1>
    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "set_node",
                    "id": p1_id,
                    "type": "person",
                    "properties": {"name": "Ada Lovelace"},
                    "valid_at": "2025-01-01T00:00:00Z",
                    "invalid_at": "2026-01-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m2}");
    let rev2 = m2["revision"].as_i64().unwrap_or(0);
    assert!(rev2 > rev1, "rev2={rev2} rev1={rev1}");

    // Current read sees updated name
    let (st, n_cur, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{n_cur}");
    assert_eq!(n_cur["properties"]["name"], "Ada Lovelace");

    // Historical read at rev1 sees original name
    let (st, n_old, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}?revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{n_old}");
    assert_eq!(n_old["properties"]["name"], "Ada");

    // As-of instant reads: p1 is valid in 2025-06-01, invalid at 2026-06-01
    let (st, list_2025, _) = req(
        port,
        "GET",
        "/v1/graphs/team_graph/nodes?as_of=2025-06-01T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{list_2025}");
    assert_eq!(list_2025["nodes"].as_array().map(Vec::len), Some(2));

    let (st, list_2026, _) = req(
        port,
        "GET",
        "/v1/graphs/team_graph/nodes?as_of=2026-06-01T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{list_2026}");
    assert_eq!(list_2026["nodes"].as_array().map(Vec::len), Some(1));
    assert_eq!(list_2026["nodes"][0]["id"], pr1_id);

    // Single node with out-of-window as_of returns 404
    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}?as_of=2026-06-01T00:00:00Z"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    // Edge read and as_of filtering
    let (st, e_ok, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/edges/{e1_id}?as_of=2025-06-01T00:00:00Z"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{e_ok}");
    assert_eq!(e_ok["type"], "works_on");

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/edges/{e1_id}?as_of=2025-12-15T00:00:00Z"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    // 6. Caller-supplied vectors
    let (st, pv, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}/vectors"),
        Some(&json!({
            "space": {"id": "custom_3d", "model": "my-embedder", "dimensions": 3, "revision": "1"},
            "vector": [1.0, 0.0, 0.0]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["id"], p1_id);
    assert_eq!(pv["space"], "custom_3d");

    let (st, _, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/team_graph/nodes/{pr1_id}/vectors"),
        Some(&json!({
            "space": {"id": "custom_3d", "model": "my-embedder", "dimensions": 3, "revision": "1"},
            "vector": [0.0, 1.0, 0.0]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);

    let (st, vs_now, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/vectors/search",
        Some(&json!({
            "space": "custom_3d",
            "vector": [0.95, 0.05, 0.0],
            "limit": 2
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vs_now}");
    assert_eq!(vs_now["hits"][0]["id"], pr1_id);

    let (st, vs, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/vectors/search",
        Some(&json!({
            "space": "custom_3d",
            "vector": [0.95, 0.05, 0.0],
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 2
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vs}");
    assert_eq!(vs["hits"][0]["id"], p1_id);

    // 7. Erase node removes it from current, historical revision, and vector search
    let (st, er, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{er}");
    assert_eq!(er["erased"], true);

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}?revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    let (st, vs_after, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/vectors/search",
        Some(&json!({
            "space": "custom_3d",
            "vector": [1.0, 0.0, 0.0],
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 5
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vs_after}");
    let hit_ids: Vec<&str> = vs_after["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits"))
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(!hit_ids.contains(&p1_id.as_str()));

    // 8. Cannot drop default graph; can drop team_graph and onto_app
    let (st, _, _) = req(port, "DELETE", "/v1/graphs/default", None, None).await;
    assert_eq!(st, 400);

    let (st, del, _) = req(port, "DELETE", "/v1/graphs/team_graph", None, None).await;
    assert_eq!(st, 200, "{del}");
    assert_eq!(del["deleted"], true);

    let (st, _, _) = req(port, "GET", "/v1/graphs/team_graph", None, None).await;
    assert_eq!(st, 404);

    let (st, _, _) = req(port, "DELETE", "/v1/graphs/onto_app", None, None).await;
    assert_eq!(st, 200);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn per_graph_scopes_return_403_on_wrong_graph_or_missing_scope() {
    let admin_tok = "adm-1111111111111111111111111111111111111111";
    let graph_x_tok = "grx-2222222222222222222222222222222222222222";
    let read_only_tok = "rdo-3333333333333333333333333333333333333333";
    let onto_x_tok = "ont-4444444444444444444444444444444444444444";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "svc_x", "kind": "service", "name": "Service X"},
            {"id": "reader", "kind": "service", "name": "Reader"},
            {"id": "onto_mgr", "kind": "service", "name": "Ontology Manager"}
        ],
        "tokens": [
            {
                "id": "t-admin",
                "user": "admin",
                "hash": token_hash(admin_tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "ontology-admin", "erase"]}
            },
            {
                "id": "t-graph-x",
                "user": "svc_x",
                "hash": token_hash(graph_x_tok),
                "catalog": [],
                "grants": {"graph_x": ["read", "write", "erase"]}
            },
            {
                "id": "t-reader",
                "user": "reader",
                "hash": token_hash(read_only_tok),
                "catalog": [],
                "grants": {"graph_x": ["read"]}
            },
            {
                "id": "t-onto-x",
                "user": "onto_mgr",
                "hash": token_hash(onto_x_tok),
                "catalog": [],
                "grants": {"onto_x": ["read", "ontology-admin"]}
            }
        ]
    }))
    .await;
    let port = live.port();

    // Admin creates graph_x, graph_y, onto_x, onto_y
    for (name, onto) in [
        ("graph_x", "none"),
        ("graph_y", "none"),
        ("onto_x", "metamodel"),
        ("onto_y", "metamodel"),
    ] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "ontology": onto})),
            Some(admin_tok),
        )
        .await;
        assert_eq!(st, 201, "{name}: {v}");
    }

    // Non-admin token gets 403 on catalog routes
    for (method, path, body) in [
        ("GET", "/v1/graphs", None),
        (
            "POST",
            "/v1/graphs",
            Some(json!({"name": "nope", "ontology": "none"})),
        ),
        ("DELETE", "/v1/graphs/graph_x", None),
    ] {
        let (st, _, _) = req(port, method, path, body.as_ref(), Some(graph_x_tok)).await;
        assert_eq!(st, 403, "{method} {path}");
    }

    // Token for graph_x CAN write & read on graph_x
    let (st, m, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/mutate",
        Some(&json!({
            "operations": [{"op": "add_node", "type": "note", "properties": {"k": "v"}}]
        })),
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 200, "{m}");
    let node_id = m["results"][0]["id"].as_str().unwrap_or("").to_owned();

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/graph_x/nodes/{node_id}"),
        None,
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 200);

    // Token for graph_x gets 403 on EVERY route targeting graph_y
    let (st, _, _) = req(port, "GET", "/v1/graphs/graph_y", None, Some(graph_x_tok)).await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/graph_y/nodes",
        None,
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_y/mutate",
        Some(&json!({"operations": [{"op": "add_node", "type": "note"}]})),
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "DELETE",
        "/v1/graphs/graph_y/nodes/any",
        None,
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/graph_y/nodes/any/vectors",
        Some(&json!({"space": {"id": "s"}, "vector": [1.0, 0.0]})),
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_y/vectors/search",
        Some(&json!({"space": "s", "vector": [1.0, 0.0]})),
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);

    // Read-only token on graph_x can read, gets 403 on write and erase
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/graph_x/nodes",
        None,
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/mutate",
        Some(&json!({"operations": [{"op": "add_node", "type": "note"}]})),
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/graph_x/nodes/{node_id}"),
        None,
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 403);

    // Ontology-admin token on onto_x can import into onto_x (without write scope!), gets 403 on onto_y
    let onto_doc = json!({
        "name": "onto_x",
        "node_types": [{"name": "item"}],
        "edge_types": []
    });
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_x/ontology/import",
        Some(&onto_doc),
        Some(onto_x_tok),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_y/ontology/import",
        Some(&onto_doc),
        Some(onto_x_tok),
    )
    .await;
    assert_eq!(st, 403);

    // Cleanup
    for name in ["graph_x", "graph_y", "onto_x", "onto_y"] {
        let _ = req(
            port,
            "DELETE",
            &format!("/v1/graphs/{name}"),
            None,
            Some(admin_tok),
        )
        .await;
    }

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_ontology_export_requires_read_on_ontology_graph_and_rejects_mismatching_revision() {
    let admin_tok = "tok-pinned-admin-111111111111111111111111";
    let pin_only_tok = "tok-pinned-only-2222222222222222222222222";
    let both_tok = "tok-pinned-both-3333333333333333333333333";
    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [{"id": "u1", "kind": "user", "name": "U1"}],
        "tokens": [
            {
                "id": "adm",
                "user": "u1",
                "hash": token_hash(admin_tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "ontology-admin", "erase"]}
            },
            {
                "id": "pin-only",
                "user": "u1",
                "hash": token_hash(pin_only_tok),
                "grants": {"pinned_g": ["read"]}
            },
            {
                "id": "both",
                "user": "u1",
                "hash": token_hash(both_tok),
                "grants": {"pinned_g": ["read"], "onto_g": ["read"]}
            }
        ]
    }))
    .await;
    let port = live.port();

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_g", "ontology": "metamodel"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201);

    let rev1 = json!({
        "node_types": [{"name": "person", "properties": [{"name": "name", "value_type": "string", "required": true}]}],
        "edge_types": []
    });
    let (st, rev1_out, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_g/ontology/import",
        Some(&rev1),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{rev1_out}");
    let rev1_num = rev1_out["revision"]
        .as_i64()
        .unwrap_or_else(|| panic!("revision missing in {rev1_out}"));

    let rev2 = json!({
        "node_types": [{"name": "robot", "properties": [{"name": "serial", "value_type": "string", "required": true}]}],
        "edge_types": []
    });
    let (st, rev2_out, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_g/ontology/import",
        Some(&rev2),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{rev2_out}");
    let rev2_num = rev2_out["revision"]
        .as_i64()
        .unwrap_or_else(|| panic!("revision missing in {rev2_out}"));
    assert_ne!(rev1_num, rev2_num);

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "pinned_g", "ontology": {"graph": "onto_g", "revision": rev1_num}})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    // Caller with Read on pinned_g only (missing Read on onto_g) must get 403.
    let (st, v, _) = req(
        port,
        "GET",
        "/v1/graphs/pinned_g/ontology",
        None,
        Some(pin_only_tok),
    )
    .await;
    assert_eq!(st, 403, "expected 403 without Read on r.graph: {v}");

    // Mismatching ?revision= must be rejected with 400.
    let (st, v, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/pinned_g/ontology?revision={rev2_num}"),
        None,
        Some(both_tok),
    )
    .await;
    assert_eq!(st, 400, "expected 400 on mismatching ?revision=: {v}");

    // Matching ?revision= or omitted revision uses the pinned revision cleanly.
    for target in [
        "/v1/graphs/pinned_g/ontology".to_owned(),
        format!("/v1/graphs/pinned_g/ontology?revision={rev1_num}"),
    ] {
        let (st, doc, _) = req(port, "GET", &target, None, Some(both_tok)).await;
        assert_eq!(st, 200, "{target}: {doc}");
        let names: Vec<&str> = doc["node_types"]
            .as_array()
            .unwrap_or_else(|| panic!("node_types"))
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names, vec!["person"], "{target}: {doc}");
    }

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn put_vectors_rejects_configured_embedding_space_and_keeps_client_spaces_searchable() {
    let (live, _dir) = start(json!({
        "embedding_driver": "openai-compatible",
        "embedding_model": "cfg-model",
        "embedding_dimensions": 3,
    }))
    .await;
    let port = live.port();

    let (st, created, _) = req(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{"op": "write", "content": "Vector target node", "category": "decision"}]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{created}");
    let node_id = created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("id missing: {created}"))
        .to_owned();

    let (st, rejected, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/default/nodes/{node_id}/vectors"),
        Some(&json!({
            "space": {"id": "cfg-model@3", "model": "cfg-model", "dimensions": 3},
            "vector": [1.0, 0.0, 0.0]
        })),
        None,
    )
    .await;
    assert!(
        st == 400 || st == 409,
        "expected 400 or 409 for configured space, got {st}: {rejected}"
    );

    let (st, ok_put, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/default/nodes/{node_id}/vectors"),
        Some(&json!({
            "space": {"id": "client-space", "model": "client-model", "dimensions": 3},
            "vector": [0.0, 1.0, 0.0]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{ok_put}");

    let (st, hits, _) = req(
        port,
        "POST",
        "/v1/graphs/default/vectors/search",
        Some(&json!({"space": "client-space", "vector": [0.0, 1.0, 0.0], "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{hits}");
    assert_eq!(hits["hits"].as_array().map(Vec::len), Some(1), "{hits}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_graphs_accepts_graph_create_or_admin_scope() {
    let admin_tok = "adm-create-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let creator_tok = "crt-create-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let reader_tok = "rdr-create-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "adm", "kind": "user", "name": "Admin"},
            {"id": "crt", "kind": "user", "name": "Creator"},
            {"id": "rdr", "kind": "user", "name": "Reader"}
        ],
        "tokens": [
            {"id": "t-adm", "user": "adm", "hash": token_hash(admin_tok), "catalog": ["admin"], "grants": {}},
            {"id": "t-crt", "user": "crt", "hash": token_hash(creator_tok), "catalog": ["graph-create"], "grants": {}},
            {"id": "t-rdr", "user": "rdr", "hash": token_hash(reader_tok), "catalog": [], "grants": {"*": ["read"]}}
        ]
    }))
    .await;
    let port = live.port();

    let (st, body, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_by_creator", "ontology": "none"})),
        Some(creator_tok),
    )
    .await;
    assert_eq!(st, 201, "graph-create should create graph: {body}");

    let (st, list_denied, _) = req(port, "GET", "/v1/graphs", None, Some(creator_tok)).await;
    assert_eq!(st, 403, "graph-create must not list graphs: {list_denied}");

    let (st, del_denied, _) = req(
        port,
        "DELETE",
        "/v1/graphs/g_by_creator",
        None,
        Some(creator_tok),
    )
    .await;
    assert_eq!(st, 403, "graph-create must not drop graphs: {del_denied}");

    let (st, rdr_denied, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_by_reader", "ontology": "none"})),
        Some(reader_tok),
    )
    .await;
    assert_eq!(st, 403, "reader must not create graphs: {rdr_denied}");

    let (st, adm_ok, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_by_admin", "ontology": "none"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "admin should still create graphs: {adm_ok}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_cursor_does_not_leak_across_restarted_services() {
    let (live1, _dir1) = start(json!({})).await;
    let port1 = live1.port();
    for text in ["cursor probe one", "cursor probe two"] {
        let (st, body, _) = req(
            port1,
            "POST",
            "/v1/graphs/default/mutate",
            Some(&json!({"operations": [{"op": "write", "content": text, "category": "fact"}]})),
            None,
        )
        .await;
        assert_eq!(st, 200, "{body}");
    }
    let (st, page1, _) = req(
        port1,
        "POST",
        "/mcp",
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "memory_search", "arguments": {"text": "cursor probe", "limit": 1}}
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{page1}");
    let text_payload = page1["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text payload: {page1}"));
    let parsed_page: Value =
        serde_json::from_str(text_payload).unwrap_or_else(|e| panic!("{e}: {text_payload}"));
    let cursor = parsed_page["nextCursor"]
        .as_str()
        .unwrap_or_else(|| panic!("missing nextCursor: {parsed_page}"))
        .to_owned();
    live1.stop().await;

    let (live2, _dir2) = start(json!({})).await;
    let port2 = live2.port();
    let (st, page2, _) = req(
        port2,
        "POST",
        "/mcp",
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "memory_search", "arguments": {"text": "cursor probe", "limit": 1, "cursor": cursor}}
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{page2}");
    assert!(
        page2.get("error").is_some(),
        "cursor from previous instance must be rejected on new instance: {page2}"
    );
    live2.stop().await;
}
