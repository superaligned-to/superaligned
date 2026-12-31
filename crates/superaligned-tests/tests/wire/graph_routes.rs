#![recursion_limit = "256"]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("graph-routes-");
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

#[tokio::test(flavor = "multi_thread")]
async fn graph_crud_schema_apply_temporal_vectors_and_erase() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_app", "schema": "metamodel"})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["name"], "onto_app");
    assert_eq!(v["schema"]["mode"], "metamodel");

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_app", "schema": "metamodel"})),
        None,
    )
    .await;
    assert_eq!(st, 409);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "Bad-Name!", "schema": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 400);

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_app/schema/import",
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

    let (st, doc_json, _) = req(port, "GET", "/v1/graphs/onto_app/schema", None, None).await;
    assert_eq!(st, 200, "{doc_json}");
    assert_eq!(doc_json["node_types"].as_array().map(Vec::len), Some(2));
    assert_eq!(doc_json["edge_types"].as_array().map(Vec::len), Some(1));

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "team_graph", "schema": {"graph": "onto_app", "revision": 1}})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["schema"]["mode"], "pinned");
    assert_eq!(v["schema"]["graph"], "onto_app");
    assert_eq!(v["schema"]["revision"], 1);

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

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "alien", "properties": {"name": "Zorg"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "person", "properties": {}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400);

    for (op, field) in [
        (
            json!({"op": "add_node", "type": "person", "properties": {"name": "Ada"}, "valid_at": "not-a-date"}),
            "valid_at",
        ),
        (
            json!({"op": "set_node", "id": "n-1", "type": "person", "properties": {"name": "Ada"}, "invalid_at": "yesterday"}),
            "invalid_at",
        ),
        (
            json!({"op": "add_edge", "type": "works_on", "from": "a", "to": "b", "valid_at": "2025-13-45"}),
            "valid_at",
        ),
        (
            json!({"op": "set_edge", "id": "e-1", "type": "works_on", "from": "a", "to": "b", "invalid_at": "soon"}),
            "invalid_at",
        ),
        (
            json!({"op": "update_lifecycle", "target_id": "mem-0000000a", "invalid_at": "never"}),
            "invalid_at",
        ),
    ] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs/team_graph/apply",
            Some(&json!({"operations": [op]})),
            None,
        )
        .await;
        assert_eq!(st, 400, "{v}");
        assert!(v.to_string().contains(field), "{v}");
    }

    for (body, field) in [
        (
            json!({"operations": [{"op": "write", "content": "a\u{0}b", "category": "fact"}]}),
            "operations[0].content",
        ),
        (
            json!({"operations": [{"op": "add_node", "type": "person", "properties": {"name": "Ada", "tags": ["x\u{0}"]}}]}),
            "operations[0].properties.tags[0]",
        ),
    ] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs/team_graph/apply",
            Some(&body),
            None,
        )
        .await;
        assert_eq!(st, 400, "{v}");
        assert!(v.to_string().contains(field), "{v}");
    }
    let (st, v, _) = req(
        port,
        "GET",
        "/v1/graphs/team_graph/nodes?type=per%00son",
        None,
        None,
    )
    .await;
    assert_eq!(st, 400, "{v}");
    assert!(v.to_string().contains("type"), "{v}");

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
        "/v1/graphs/team_graph/apply",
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

    let (st, m1_replay, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
        Some(&batch),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1_replay}");
    assert_eq!(m1_replay["idempotent_replay"], true);
    assert_eq!(m1_replay["revision"], rev1);

    let mut reordered = batch.clone();
    if let Some(ops) = reordered["operations"].as_array_mut() {
        ops[0] = json!({
            "valid_at": "2025-01-01T00:00:00Z",
            "invalid_at": "2026-01-01T00:00:00Z",
            "properties": {"name": "Ada"},
            "type": "person",
            "ref_id": "p1",
            "op": "add_node"
        });
    }
    let (st, same_body, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
        Some(&reordered),
        None,
    )
    .await;
    assert_eq!(st, 200, "{same_body}");
    assert_eq!(same_body["idempotent_replay"], true);

    let mut other_body = batch.clone();
    other_body["operations"][0]["properties"]["name"] = json!("Grace");
    let (st, refused, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
        Some(&other_body),
        None,
    )
    .await;
    assert_eq!(st, 409, "{refused}");
    assert!(
        refused
            .to_string()
            .contains("use a new idempotency_key, or update the superaligned CLI"),
        "{refused}"
    );

    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/team_graph/apply",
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

    let (st, stats, _) = req(port, "GET", "/v1/graphs/team_graph/stats", None, None).await;
    assert_eq!(st, 200, "{stats}");
    assert_eq!(stats["graph"], "team_graph");
    assert_eq!(stats["revision"], rev2);
    assert_eq!(stats["schema"]["mode"], "pinned");
    assert_eq!(stats["schema"]["graph"], "onto_app");
    assert_eq!(stats["schema"]["revision"], 1);
    assert_eq!(stats["nodes"], 2);
    assert_eq!(stats["edges"], 1);
    assert_eq!(stats["untyped_nodes"], 0);
    assert_eq!(stats["node_types"]["person"], 1);
    assert_eq!(stats["node_types"]["project"], 1);
    assert_eq!(stats["edge_types"]["works_on"], 1);
    assert!(stats["node_statuses"].is_object(), "{stats}");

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

    let future = rev2 + 100;
    for target in [
        format!("/v1/graphs/team_graph/nodes/{p1_id}?revision={future}"),
        format!("/v1/graphs/team_graph/edges/{e1_id}?revision={future}"),
        format!("/v1/graphs/team_graph/nodes?revision={future}"),
        format!("/v1/graphs/team_graph/edges?revision={future}"),
        format!("/v1/internal/graphs/team_graph/changes?since=0&revision={future}"),
    ] {
        let (st, v, _) = req(port, "GET", &target, None, None).await;
        assert_eq!(st, 400, "{target}: {v}");
        assert!(v.to_string().contains("out of range"), "{v}");
    }

    let changes = |query: String| async move {
        let target = format!("/v1/internal/graphs/team_graph/changes?{query}");
        let (st, v, _) = req(port, "GET", &target, None, None).await;
        (st, v)
    };
    let (st, v) = changes(format!("since={rev1}")).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["revision"], rev2);
    assert_eq!(v["nodes"], json!([n_cur]));
    assert_eq!(v["removed"], json!([]));
    assert_eq!(v["has_more"], false);
    let (st, v) = changes("since=0&kind=edges".to_owned()).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["edges"][0]["id"], json!(e1_id), "{v}");
    let (st, v) = changes(format!("since={rev2}")).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["nodes"], json!([]));
    for bad in ["", "since=0&kind=words"] {
        let (st, v) = changes(bad.to_owned()).await;
        assert_eq!(st, 400, "{bad}: {v}");
    }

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

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/team_graph/nodes/{p1_id}?as_of=2026-06-01T00:00:00Z"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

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

    let (st, _, _) = req(port, "DELETE", "/v1/graphs/default", None, None).await;
    assert_eq!(st, 400);

    let (st, refused, _) = req(port, "DELETE", "/v1/graphs/onto_app", None, None).await;
    assert_eq!(st, 409, "{refused}");
    assert!(refused.to_string().contains("team_graph"), "{refused}");
    let (st, _, _) = req(port, "GET", "/v1/graphs/onto_app", None, None).await;
    assert_eq!(st, 200);

    let (st, del, _) = req(port, "DELETE", "/v1/graphs/team_graph", None, None).await;
    assert_eq!(st, 200, "{del}");
    assert_eq!(del["deleted"], true);

    let (st, _, _) = req(port, "GET", "/v1/graphs/team_graph", None, None).await;
    assert_eq!(st, 404);
    let (st, _, _) = req(port, "GET", "/v1/graphs/team_graph/stats", None, None).await;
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
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]}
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
                "grants": {"onto_x": ["read", "schema-admin"]}
            }
        ]
    }))
    .await;
    let port = live.port();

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
            Some(&json!({"name": name, "schema": onto})),
            Some(admin_tok),
        )
        .await;
        assert_eq!(st, 201, "{name}: {v}");
    }

    for (method, path, body) in [
        ("GET", "/v1/graphs", None),
        (
            "POST",
            "/v1/graphs",
            Some(json!({"name": "nope", "schema": "none"})),
        ),
        ("DELETE", "/v1/graphs/graph_x", None),
    ] {
        let (st, _, _) = req(port, method, path, body.as_ref(), Some(graph_x_tok)).await;
        assert_eq!(st, 403, "{method} {path}");
    }

    let (st, m, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"k": "v"}},
                {"op": "write", "category": "fact", "content": "graph_x stores sapphire shards"}
            ]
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
        "GET",
        "/v1/graphs/graph_y/stats",
        None,
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_y/recalls",
        Some(&json!({"prompt": "sapphire shards"})),
        Some(graph_x_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_y/apply",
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
        "GET",
        "/v1/graphs/graph_x/nodes",
        None,
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 200);
    let (st, stats_x, _) = req(
        port,
        "GET",
        "/v1/graphs/graph_x/stats",
        None,
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 200, "{stats_x}");
    assert_eq!(stats_x["graph"], "graph_x");
    assert_eq!(stats_x["nodes"], 2);
    assert_eq!(stats_x["node_types"]["note"], 1);
    assert_eq!(stats_x["node_types"]["fact"], 1);
    let (st, rec_x, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/recalls",
        Some(&json!({"prompt": "sapphire shards", "withMemories": true})),
        Some(read_only_tok),
    )
    .await;
    assert_eq!(st, 200, "{rec_x}");
    assert!(
        rec_x["context"]
            .as_str()
            .is_some_and(|c| c.contains("sapphire shards")),
        "{rec_x}"
    );
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/missing_graph/recalls",
        Some(&json!({"prompt": "sapphire shards"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/apply",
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

    let onto_doc = json!({
        "name": "onto_x",
        "node_types": [{"name": "item"}],
        "edge_types": []
    });
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_x/schema/import",
        Some(&onto_doc),
        Some(onto_x_tok),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_y/schema/import",
        Some(&onto_doc),
        Some(onto_x_tok),
    )
    .await;
    assert_eq!(st, 403);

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
async fn pinned_schema_export_requires_read_on_schema_graph_and_rejects_mismatching_revision() {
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
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]}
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
        Some(&json!({"name": "onto_g", "schema": "metamodel"})),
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
        "/v1/graphs/onto_g/schema/import",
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
        "/v1/graphs/onto_g/schema/import",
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
        Some(&json!({"name": "pinned_g", "schema": {"graph": "onto_g", "revision": rev1_num}})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let (st, v, _) = req(
        port,
        "GET",
        "/v1/graphs/pinned_g/schema",
        None,
        Some(pin_only_tok),
    )
    .await;
    assert_eq!(st, 403, "expected 403 without Read on r.graph: {v}");

    let (st, v, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/pinned_g/schema?revision={rev2_num}"),
        None,
        Some(both_tok),
    )
    .await;
    assert_eq!(st, 400, "expected 400 on mismatching ?revision=: {v}");

    for target in [
        "/v1/graphs/pinned_g/schema".to_owned(),
        format!("/v1/graphs/pinned_g/schema?revision={rev1_num}"),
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
        Some(&json!({"name": "g_by_creator", "schema": "none"})),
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
        Some(&json!({"name": "g_by_reader", "schema": "none"})),
        Some(reader_tok),
    )
    .await;
    assert_eq!(st, 403, "reader must not create graphs: {rdr_denied}");

    let (st, adm_ok, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_by_admin", "schema": "none"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "admin should still create graphs: {adm_ok}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn put_graph_schema_rebinds_with_validation_shorthand_and_scopes() {
    let admin_tok = "adm-bind-111111111111111111111111111111111111";
    let write_only_tok = "wro-bind-222222222222222222222222222222222222";
    let admin_no_ont_read = "anr-bind-333333333333333333333333333333333333";
    let admin_with_ont_read = "awr-bind-444444444444444444444444444444444444";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [{"id": "u1", "kind": "user", "name": "U1"}],
        "tokens": [
            {
                "id": "t-adm",
                "user": "u1",
                "hash": token_hash(admin_tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]}
            },
            {
                "id": "t-write-only",
                "user": "u1",
                "hash": token_hash(write_only_tok),
                "grants": {"work_g": ["read", "write"], "onto_bind": ["read"]}
            },
            {
                "id": "t-no-ont-read",
                "user": "u1",
                "hash": token_hash(admin_no_ont_read),
                "grants": {"work_g": ["read", "write", "schema-admin"]}
            },
            {
                "id": "t-with-ont-read",
                "user": "u1",
                "hash": token_hash(admin_with_ont_read),
                "grants": {
                    "work_g": ["read", "write", "schema-admin"],
                    "onto_bind": ["read"]
                }
            }
        ]
    }))
    .await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "onto_bind", "schema": "metamodel"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let (st, r1, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_bind/schema/import",
        Some(&json!({
            "node_types": [
                {"name": "item", "properties": [{"name": "name", "value_type": "string", "required": true}]}
            ],
            "edge_types": []
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{r1}");
    let rev1 = r1["revision"].as_i64().unwrap_or(0);

    let (st, r2, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_bind/schema/import",
        Some(&json!({
            "node_types": [
                {
                    "name": "item",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true},
                        {"name": "tag", "value_type": "string", "required": false}
                    ]
                },
                {"name": "note", "properties": [{"name": "text", "value_type": "string", "required": true}]}
            ],
            "edge_types": []
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{r2}");
    let rev2 = r2["revision"].as_i64().unwrap_or(0);

    let (st, r3, _) = req(
        port,
        "POST",
        "/v1/graphs/onto_bind/schema/import",
        Some(&json!({
            "node_types": [
                {
                    "name": "item",
                    "properties": [
                        {"name": "name", "value_type": "string", "required": true},
                        {"name": "code", "value_type": "integer", "required": true}
                    ]
                }
            ],
            "edge_types": []
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{r3}");
    let rev3 = r3["revision"].as_i64().unwrap_or(0);

    let (st, created, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "work_g", "schema": format!("onto_bind@{rev1}")})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{created}");
    assert_eq!(created["schema"]["mode"], "pinned");
    assert_eq!(created["schema"]["graph"], "onto_bind");
    assert_eq!(created["schema"]["revision"], rev1);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/work_g/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "item", "properties": {"name": "widget"}}
            ]
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": format!("onto_bind@{rev2}")})),
        Some(write_only_tok),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": format!("onto_bind@{rev2}")})),
        Some(admin_no_ont_read),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({})),
        Some(admin_with_ont_read),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": "metamodel"})),
        Some(admin_with_ont_read),
    )
    .await;
    assert_eq!(st, 400);

    let (st, bad, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": format!("onto_bind@{rev3}")})),
        Some(admin_with_ont_read),
    )
    .await;
    assert_eq!(st, 400, "{bad}");

    let (st, ok_v2, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": format!("onto_bind@{rev2}")})),
        Some(admin_with_ont_read),
    )
    .await;
    assert_eq!(st, 200, "{ok_v2}");
    assert_eq!(ok_v2["name"], "work_g");
    assert_eq!(ok_v2["schema"]["mode"], "pinned");
    assert_eq!(ok_v2["schema"]["graph"], "onto_bind");
    assert_eq!(ok_v2["schema"]["revision"], rev2);
    assert!(ok_v2["revision"].is_i64());

    let (st, ok_none, _) = req(
        port,
        "PUT",
        "/v1/graphs/work_g/schema",
        Some(&json!({"schema": "none"})),
        Some(admin_no_ont_read),
    )
    .await;
    assert_eq!(st, 200, "{ok_none}");
    assert_eq!(ok_none["schema"]["mode"], "none");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_and_edges_paginate_with_offset_has_more_and_as_of() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "pg_page", "schema": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    let (st, applied, _) = req(
        port,
        "POST",
        "/v1/graphs/pg_page/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "n0", "type": "item", "properties": {"k": 0}, "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "n1", "type": "item", "properties": {"k": 1}, "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "n2", "type": "item", "properties": {"k": 2}, "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "n3", "type": "item", "properties": {"k": 3}, "valid_at": "2025-01-01T00:00:00Z", "invalid_at": "2025-06-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "n4", "type": "item", "properties": {"k": 4}, "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_edge", "type": "rel", "from": "n0", "to": "n1", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_edge", "type": "rel", "from": "n0", "to": "n2", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_edge", "type": "rel", "from": "n0", "to": "n3", "valid_at": "2025-01-01T00:00:00Z", "invalid_at": "2025-06-01T00:00:00Z"},
                {"op": "add_edge", "type": "rel", "from": "n0", "to": "n4", "valid_at": "2025-01-01T00:00:00Z"}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{applied}");

    let (st, full_nodes, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/nodes?type=item",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{full_nodes}");
    assert_eq!(full_nodes["has_more"], false);
    assert!(full_nodes.get("next_offset").is_none());
    let all_node_ids: Vec<&str> = full_nodes["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(all_node_ids.len(), 5);

    let mut collected = Vec::new();
    let mut offset = 0u64;
    loop {
        let (st, page, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/pg_page/nodes?type=item&limit=2&offset={offset}"),
            None,
            None,
        )
        .await;
        assert_eq!(st, 200, "{page}");
        let ids: Vec<String> = page["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["id"].as_str().map(str::to_owned))
            .collect();
        collected.extend(ids);
        if page["has_more"] == true {
            offset = page["next_offset"].as_u64().unwrap_or(0);
        } else {
            assert!(page.get("next_offset").is_none());
            break;
        }
    }
    let collected_refs: Vec<&str> = collected.iter().map(String::as_str).collect();
    assert_eq!(collected_refs, all_node_ids);

    let (st, as_of_p1, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/nodes?type=item&as_of=2025-07-01T00:00:00Z&limit=2&offset=0",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{as_of_p1}");
    assert_eq!(as_of_p1["nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(as_of_p1["has_more"], true);
    assert_eq!(as_of_p1["next_offset"], 2);

    let (st, as_of_p2, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/nodes?type=item&as_of=2025-07-01T00:00:00Z&limit=2&offset=2",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{as_of_p2}");
    assert_eq!(as_of_p2["nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(as_of_p2["has_more"], false);
    assert!(as_of_p2.get("next_offset").is_none());

    let (st, e_p1, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/edges?type=rel&as_of=2025-07-01T00:00:00Z&limit=2&offset=0",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{e_p1}");
    assert_eq!(e_p1["edges"].as_array().map(Vec::len), Some(2));
    assert_eq!(e_p1["has_more"], true);
    assert_eq!(e_p1["next_offset"], 2);

    let (st, e_p2, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/edges?type=rel&as_of=2025-07-01T00:00:00Z&limit=2&offset=2",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{e_p2}");
    assert_eq!(e_p2["edges"].as_array().map(Vec::len), Some(1));
    assert_eq!(e_p2["has_more"], false);
    assert!(e_p2.get("next_offset").is_none());

    for bad in [
        "/v1/graphs/pg_page/nodes?offset=-1",
        "/v1/graphs/pg_page/nodes?offset=abc",
        "/v1/graphs/pg_page/edges?offset=-1",
    ] {
        let (st, resp, _) = req(port, "GET", bad, None, None).await;
        assert_eq!(st, 400, "{bad}: {resp}");
    }

    let ops: Vec<Value> = (0..105)
        .map(|k| json!({"op": "add_node", "type": "bulk", "properties": {"k": k}}))
        .collect();
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/pg_page/apply",
        Some(&json!({"operations": ops})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{v}");
    for target in [
        "/v1/graphs/pg_page/nodes?type=bulk",
        "/v1/graphs/pg_page/nodes?type=bulk&as_of=2030-01-01T00:00:00Z",
    ] {
        let (st, page, _) = req(port, "GET", target, None, None).await;
        assert_eq!(st, 200, "{page}");
        assert_eq!(
            page["nodes"].as_array().map(Vec::len),
            Some(100),
            "{target}"
        );
        assert_eq!(page["has_more"], true, "{target}");
        assert_eq!(page["next_offset"], 100, "{target}");
    }
    let (st, resp, _) = req(
        port,
        "GET",
        "/v1/graphs/pg_page/nodes?limit=1001",
        None,
        None,
    )
    .await;
    assert_eq!(st, 400, "{resp}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn node_reads_as_of_hide_memories_before_they_were_created() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, applied, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({"operations": [{"op": "write", "content": "The cache runs on Redis.", "category": "fact"}]})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{applied}");
    let id = applied["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{applied}"))
        .to_owned();

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{id}?as_of=2000-01-01T00:00:00Z"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    let ids_at = |page: &Value| -> Vec<String> {
        page["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["id"].as_str().map(str::to_owned))
            .collect()
    };
    let (st, now, _) = req(
        port,
        "GET",
        "/v1/graphs/default/nodes?as_of=2100-01-01T00:00:00Z&limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{now}");
    assert!(ids_at(&now).contains(&id), "{now}");
    let (st, then, _) = req(
        port,
        "GET",
        "/v1/graphs/default/nodes?as_of=2000-01-01T00:00:00Z&limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{then}");
    assert!(!ids_at(&then).contains(&id), "{then}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_default_graph_derives_typed_bare_entities_and_gc_cleans_legacy_noise() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, bad_turn, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "t0", "type": "turn", "properties": {"session": "s-raw", "content": "raw dump"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400, "{bad_turn}");

    let (st, applied, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "proj", "type": "project", "properties": {"name": "project:superaligned"}},
                {"op": "add_node", "ref_id": "t0", "type": "turn", "properties": {"session": "s1", "content": "context turn"}},
                {"op": "add_node", "ref_id": "t1", "type": "turn", "properties": {"session": "s1", "content": "cited turn"}},
                {"op": "write", "ref_id": "m1", "content": "superaligned runs deterministically", "category": "fact", "entity_ref": "project:superaligned", "session_key": "s1"},
                {"op": "write", "ref_id": "m2", "content": "rust_async uses tokio", "category": "fact", "entity_ref": "rust_async", "session_key": "s1"},
                {"op": "add_edge", "type": "source", "from": "m1", "to": "t1"},
                {"op": "add_edge", "type": "co_occurs", "from": "m1", "to": "m2"}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{applied}");
    let proj_id = applied["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("proj id missing: {applied}"))
        .to_owned();

    let (st, stats_before, _) = req(port, "GET", "/v1/graphs/default/stats", None, None).await;
    assert_eq!(st, 200, "{stats_before}");
    assert_eq!(stats_before["untyped_nodes"], 0, "{stats_before}");
    assert_eq!(stats_before["node_types"]["project"], 1, "{stats_before}");
    assert_eq!(stats_before["node_types"]["topic"], 1, "{stats_before}");
    assert_eq!(stats_before["edge_types"]["co_occurs"], 1, "{stats_before}");

    let (st, proj_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{proj_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{proj_node}");
    assert_eq!(
        proj_node["properties"]["name"], "superaligned",
        "{proj_node}"
    );

    let rev_before = stats_before["revision"].as_u64().unwrap_or(0);
    let (st, dry, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({"dry_run": true})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{dry}");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["revision"], rev_before);
    assert_eq!(dry["orphan_turns_pruned"], 1);
    assert_eq!(dry["co_occurs_edges_removed"], 1);

    let (st, ran, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({"dry_run": false})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{ran}");
    assert_eq!(ran["dry_run"], false);
    assert_eq!(ran["orphan_turns_pruned"], 1);
    assert_eq!(ran["co_occurs_edges_removed"], 1);
    let rev_after = ran["revision"].as_u64().unwrap_or(0);
    assert_eq!(rev_after, rev_before + 1);

    let (st, stats_after, _) = req(port, "GET", "/v1/graphs/default/stats", None, None).await;
    assert_eq!(st, 200, "{stats_after}");
    assert_eq!(stats_after["untyped_nodes"], 0);
    assert_eq!(stats_after["node_types"]["turn"], 1);
    assert!(stats_after["edge_types"].get("co_occurs").is_none());

    let (st, noop, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{noop}");
    assert_eq!(noop["revision"], rev_after);
    assert_eq!(noop["orphan_turns_pruned"], 0);
    assert_eq!(noop["co_occurs_edges_removed"], 0);
    assert_eq!(noop["memories_promoted"], 0);
    assert_eq!(noop["empty_memories_closed"], 0);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_rejects_memory_category_node_ops_and_gc_repairs_legacy_malformed_memories() {
    use superaligned_engine::core::graph::types::Node;

    let (live, dir) = start(json!({})).await;
    let port = live.port();

    let (st, bad_add_prop, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "fact", "properties": {"content": "misplaced memory text"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400, "{bad_add_prop}");
    assert_eq!(bad_add_prop["error"]["code"], "invalid_request");
    assert!(
        bad_add_prop["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("write")),
        "{bad_add_prop}"
    );

    let (st, bad_add_empty, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "decision", "properties": {}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400, "{bad_add_empty}");
    assert_eq!(bad_add_empty["error"]["code"], "invalid_request");

    let (st, added_person, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "person", "properties": {"name": "Grace"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{added_person}");
    let person_id = added_person["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("person id missing: {added_person}"))
        .to_owned();

    let (st, bad_set, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {"op": "set_node", "id": person_id, "type": "fact", "properties": {"content": "still misplaced"}}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 400, "{bad_set}");
    assert_eq!(bad_set["error"]["code"], "invalid_request");

    let storage = dir.storage();
    let promoted = storage
        .add_node(Node {
            kind: "fact".to_owned(),
            properties: json!({"content": "Helium pipeline deploys via staged canary"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            ..Node::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let empty_node = storage
        .add_node(Node {
            kind: "decision".to_owned(),
            ..Node::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let (st, dry, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({"dry_run": true})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{dry}");
    assert_eq!(dry["memories_promoted"], 1, "{dry}");
    assert_eq!(dry["empty_memories_closed"], 1, "{dry}");

    let (st, ran, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({"dry_run": false})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{ran}");
    assert_eq!(ran["memories_promoted"], 1, "{ran}");
    assert_eq!(ran["empty_memories_closed"], 1, "{ran}");

    let (st, repaired_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{}", promoted.id),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{repaired_node}");
    assert_eq!(
        repaired_node["content"],
        "Helium pipeline deploys via staged canary"
    );
    assert!(repaired_node["properties"].get("content").is_none());

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{}", empty_node.id),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    let (st, recalled, _) = req(
        port,
        "POST",
        "/v1/graphs/default/recalls",
        Some(&json!({"prompt": "Helium pipeline deploys via staged canary"})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{recalled}");
    let ids: Vec<&str> = recalled["includedMemories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    assert!(
        ids.contains(&promoted.id.as_str()),
        "promoted memory must appear in HTTP recall: {recalled}"
    );

    let (st, linked_write, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "write",
                    "category": "fact",
                    "content": "Canary rollout checks healthz before promoting traffic",
                    "links": [{"kind": "supports", "targetId": promoted.id}]
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{linked_write}");
    let peer_id = linked_write["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("peer memory id missing: {linked_write}"))
        .to_owned();

    let (st, lifecycle_ops, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "add_links",
                    "target_id": promoted.id,
                    "links": [{"kind": "elaborates", "targetId": peer_id}]
                },
                {
                    "op": "update_attributes",
                    "target_id": promoted.id,
                    "patch": {"owner": "platform"}
                },
                {
                    "op": "retract",
                    "target_id": promoted.id,
                    "cause": "direct",
                    "reason": "replaced by v2 rollout policy"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lifecycle_ops}");
    assert_eq!(lifecycle_ops["results"][0]["kind"], "links_added");
    assert_eq!(lifecycle_ops["results"][0]["changed"], true);
    assert_eq!(lifecycle_ops["results"][1]["kind"], "attributes_updated");
    assert_eq!(lifecycle_ops["results"][1]["changed"], true);
    assert_eq!(lifecycle_ops["results"][2]["kind"], "retracted");
    assert_eq!(lifecycle_ops["results"][2]["replay"], false);

    let (st, after_retract, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{}", promoted.id),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{after_retract}");
    assert_eq!(
        after_retract["properties"]["structuredAttributes"]["owner"],
        "platform"
    );
    assert_eq!(
        after_retract["properties"]["retractionReason"],
        "replaced by v2 rollout policy"
    );

    let (st, recalled_after, _) = req(
        port,
        "POST",
        "/v1/graphs/default/recalls",
        Some(&json!({"prompt": "Helium pipeline deploys via staged canary"})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{recalled_after}");
    let after_ids: Vec<&str> = recalled_after["includedMemories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    assert!(
        !after_ids.contains(&promoted.id.as_str()),
        "retracted UUID memory must drop from HTTP recall: {recalled_after}"
    );

    let (st, noop, _) = req(
        port,
        "POST",
        "/v1/graphs/default/gc",
        Some(&json!({})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{noop}");
    assert_eq!(noop["memories_promoted"], 0, "{noop}");
    assert_eq!(noop["empty_memories_closed"], 0, "{noop}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_graphs_pinning_a_schema_requires_read_on_it() {
    let admin_tok = "adm-pin-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let creator_tok = "crt-pin-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let reader_tok = "rdr-pin-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [{"id": "u1", "kind": "user", "name": "U1"}],
        "tokens": [
            {"id": "t-adm", "user": "u1", "hash": token_hash(admin_tok), "catalog": ["admin"], "grants": {"*": ["read", "write", "schema-admin"]}},
            {"id": "t-crt", "user": "u1", "hash": token_hash(creator_tok), "catalog": ["graph-create"], "grants": {}},
            {"id": "t-rdr", "user": "u1", "hash": token_hash(reader_tok), "catalog": ["graph-create"], "grants": {"priv_onto": ["read"]}}
        ]
    }))
    .await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "priv_onto", "schema": "metamodel"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs/priv_onto/schema/import",
        Some(&json!({
            "name": "priv_onto",
            "node_types": [{"name": "person", "description": "A person"}],
            "edge_types": []
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_pin_denied", "schema": {"graph": "priv_onto"}})),
        Some(creator_tok),
    )
    .await;
    assert_eq!(st, 403, "pinning without read must be refused: {v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_pin_ok", "schema": {"graph": "priv_onto"}})),
        Some(reader_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internal_embedding_routes_check_scope_on_the_requested_graph() {
    let admin_tok = "adm-int-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";
    let alpha_tok = "alp-int-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [{"id": "u1", "kind": "user", "name": "U1"}],
        "tokens": [
            {"id": "t-adm", "user": "u1", "hash": token_hash(admin_tok), "catalog": ["admin"], "grants": {}},
            {"id": "t-alp", "user": "u1", "hash": token_hash(alpha_tok), "catalog": [], "grants": {"alpha": ["read", "erase"]}}
        ]
    }))
    .await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha", "schema": "none"})),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 201, "{v}");

    let (st, v, _) = req(
        port,
        "GET",
        "/v1/internal/embeddings/status?graph=alpha",
        None,
        Some(alpha_tok),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, v, _) = req(
        port,
        "GET",
        "/v1/internal/embeddings/status",
        None,
        Some(alpha_tok),
    )
    .await;
    assert_eq!(st, 403, "{v}");

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/internal/embeddings/clear",
        Some(&json!({"graph": "alpha"})),
        Some(alpha_tok),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, v, _) = req(
        port,
        "POST",
        "/v1/internal/embeddings/clear",
        Some(&json!({"graph": "default"})),
        Some(alpha_tok),
    )
    .await;
    assert_eq!(st, 403, "{v}");

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_graph_renames_moves_default_and_blocks_deleting_current_default() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, list, _) = req(port, "GET", "/v1/graphs", None, None).await;
    assert_eq!(st, 200, "{list}");
    let default_entry = list["graphs"]
        .as_array()
        .and_then(|arr| arr.iter().find(|g| g["name"] == "default"))
        .unwrap_or_else(|| panic!("default missing: {list}"));
    assert_eq!(default_entry["is_default"], true);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{"op": "write", "content": "Default graph uses PostgreSQL.", "category": "fact"}]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);

    let (st, created, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "work", "schema": "default"})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{created}");
    assert_eq!(created["is_default"], false);

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/work/apply",
        Some(&json!({
            "operations": [{"op": "write", "content": "Work graph uses ClickHouse analytics.", "category": "fact"}]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);

    for bad_body in [
        json!({}),
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": "Invalid-Name"}),
        json!({"is_default": false}),
    ] {
        let (st, v, _) = req(port, "PATCH", "/v1/graphs/default", Some(&bad_body), None).await;
        assert_eq!(st, 400, "{bad_body}: {v}");
    }

    let (st, v, _) = req(
        port,
        "PATCH",
        "/v1/graphs/default",
        Some(&json!({"name": "work"})),
        None,
    )
    .await;
    assert_eq!(st, 409, "{v}");

    let (st, renamed, _) = req(
        port,
        "PATCH",
        "/v1/graphs/default",
        Some(&json!({"name": "personal"})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{renamed}");
    assert_eq!(renamed["name"], "personal");
    assert_eq!(renamed["is_default"], true);

    let (st, _, _) = req(port, "GET", "/v1/graphs/default", None, None).await;
    assert_eq!(st, 404);
    let (st, got_personal, _) = req(port, "GET", "/v1/graphs/personal", None, None).await;
    assert_eq!(st, 200, "{got_personal}");
    assert_eq!(got_personal["is_default"], true);

    let (st, rec_personal, _) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "PostgreSQL", "withMemories": true})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{rec_personal}");
    assert!(
        rec_personal["context"]
            .as_str()
            .is_some_and(|c| c.contains("PostgreSQL")),
        "{rec_personal}"
    );

    let (st, _, _) = req(port, "DELETE", "/v1/graphs/personal", None, None).await;
    assert_eq!(st, 400);

    let (st, moved, _) = req(
        port,
        "PATCH",
        "/v1/graphs/work",
        Some(&json!({"is_default": true})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{moved}");
    assert_eq!(moved["name"], "work");
    assert_eq!(moved["is_default"], true);

    let (st, rec_work, _) = req(
        port,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "ClickHouse", "withMemories": true})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{rec_work}");
    assert!(
        rec_work["context"]
            .as_str()
            .is_some_and(|c| c.contains("ClickHouse")),
        "{rec_work}"
    );

    let (st, _, _) = req(port, "DELETE", "/v1/graphs/work", None, None).await;
    assert_eq!(st, 400);

    let (st, v, _) = req(
        port,
        "PATCH",
        "/v1/graphs/ontology_default",
        Some(&json!({"is_default": true})),
        None,
    )
    .await;
    assert_eq!(st, 400, "{v}");

    let (st, deleted, _) = req(port, "DELETE", "/v1/graphs/personal", None, None).await;
    assert_eq!(st, 200, "{deleted}");
    assert_eq!(deleted["deleted"], true);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_ontology_routes_fields_tools_and_scope_still_work() {
    let tok = "old-names-11111111111111111111111111111111111";
    let reader = "old-names-22222222222222222222222222222222222";
    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [{"id": "u1", "kind": "user", "name": "U1"}],
        "tokens": [
            {
                "id": "t-old",
                "user": "u1",
                "hash": token_hash(tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "ontology-admin"]}
            },
            {
                "id": "t-read",
                "user": "u1",
                "hash": token_hash(reader),
                "grants": {"*": ["read"]}
            }
        ]
    }))
    .await;
    let port = live.port();
    let send = async |method: &str, target: &str, body: Option<Value>, token: &str| {
        let (st, v, _) = req(port, method, target, body.as_ref(), Some(token)).await;
        (st, v)
    };
    let rpc = async |method: &str, params: Value| {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        send("POST", "/mcp", Some(msg), tok).await.1
    };

    let (st, onto) = send(
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_old", "ontology": "metamodel"})),
        tok,
    )
    .await;
    assert_eq!(st, 201, "{onto}");
    assert_eq!(onto["schema"], json!({"mode": "metamodel"}));
    assert_eq!(onto["ontology"], onto["schema"]);

    let doc = json!({"node_types": [{"name": "item"}], "edge_types": []});
    let (st, imported) = send(
        "POST",
        "/v1/graphs/onto_old/ontology/import",
        Some(doc.clone()),
        tok,
    )
    .await;
    assert_eq!(st, 200, "{imported}");
    assert_eq!(imported["node_types"], 1);
    for path in ["ontology/import", "schema/import"] {
        let target = format!("/v1/graphs/onto_old/{path}");
        let (st, v) = send("POST", &target, Some(doc.clone()), reader).await;
        assert_eq!(st, 403, "{path}: {v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("schema-admin")),
            "{path}: {v}"
        );
    }
    assert_eq!(
        send("GET", "/v1/graphs/onto_old/ontology", None, tok).await,
        send("GET", "/v1/graphs/onto_old/schema", None, tok).await
    );

    let (st, both) = send(
        "POST",
        "/v1/graphs",
        Some(json!({"name": "app", "schema": "none", "ontology": "none"})),
        tok,
    )
    .await;
    assert_eq!(st, 201, "{both}");
    let (st, bound) = send(
        "PUT",
        "/v1/graphs/app/ontology",
        Some(json!({"ontology": "onto_old@1"})),
        tok,
    )
    .await;
    assert_eq!(st, 200, "{bound}");
    assert_eq!(
        bound["schema"],
        json!({"mode": "pinned", "graph": "onto_old", "revision": 1})
    );
    assert_eq!(bound["ontology"], bound["schema"]);
    for target in ["/v1/graphs/app", "/v1/graphs/app/stats"] {
        let (st, v) = send("GET", target, None, tok).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["schema"], bound["schema"], "{target}");
        assert_eq!(v["ontology"], bound["schema"], "{target}");
    }
    let (_, listed) = send("GET", "/v1/graphs", None, tok).await;
    for g in listed["graphs"].as_array().into_iter().flatten() {
        assert!(g["schema"]["mode"].is_string(), "{g}");
        assert_eq!(g["ontology"], g["schema"]);
    }

    let conflict = "schema and ontology must match when both are given";
    for (method, target, body) in [
        (
            "POST",
            "/v1/graphs",
            json!({"name": "bad", "schema": "none", "ontology": "default"}),
        ),
        (
            "PUT",
            "/v1/graphs/app/schema",
            json!({"schema": "none", "ontology": "onto_old@1"}),
        ),
        (
            "PUT",
            "/v1/graphs/app/ontology",
            json!({"schema": "none", "ontology": "onto_old@1"}),
        ),
    ] {
        let (st, v) = send(method, target, Some(body), tok).await;
        assert_eq!(st, 400, "{method} {target}: {v}");
        assert_eq!(v["error"]["code"], "invalid_request");
        assert_eq!(v["error"]["message"], conflict);
    }

    let tools = rpc("tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for name in ["schema_get", "schema_bind", "schema_import"] {
        assert!(names.contains(&name), "{name} missing from {names:?}");
    }
    assert!(!tools.to_string().to_lowercase().contains("ontolog"));

    let mut docs = Vec::new();
    for name in ["ontology_get", "schema_get"] {
        let got = rpc(
            "tools/call",
            json!({"name": name, "arguments": {"graph": "onto_old"}}),
        )
        .await;
        assert!(got.get("error").is_none(), "{name}: {got}");
        docs.push(got["result"].clone());
    }
    assert_eq!(docs[0], docs[1]);
    for (name, args) in [
        ("ontology_import", {
            let mut args = doc.clone();
            args["graph"] = json!("onto_old");
            args
        }),
        (
            "ontology_bind",
            json!({"graph": "app", "ontology": "onto_old"}),
        ),
        (
            "graph_create",
            json!({"name": "app_mcp", "ontology": "none"}),
        ),
    ] {
        let got = rpc("tools/call", json!({"name": name, "arguments": args})).await;
        assert_eq!(got["result"]["isError"], false, "{name}: {got}");
    }
    for (name, args) in [
        (
            "schema_bind",
            json!({"graph": "app", "schema": "none", "ontology": "default"}),
        ),
        (
            "graph_create",
            json!({"name": "bad", "schema": "none", "ontology": "default"}),
        ),
    ] {
        let got = rpc("tools/call", json!({"name": name, "arguments": args})).await;
        assert_eq!(got["error"]["message"], conflict, "{name}: {got}");
        assert_eq!(got["error"]["data"]["code"], "invalid_request");
    }

    live.stop().await;
}

struct Held {
    nodes: BTreeMap<String, Value>,
    edges: BTreeMap<String, Value>,
    revision: u64,
}

async fn get_ok(port: u16, target: &str) -> Value {
    let (st, v, _) = req(port, "GET", target, None, None).await;
    assert_eq!(st, 200, "{target}: {v}");
    v
}

async fn post_ok(port: u16, target: &str, body: Value) -> Value {
    let (st, v, _) = req(port, "POST", target, Some(&body), None).await;
    assert_eq!(st, 200, "{target}: {v}");
    v
}

async fn apply_ok(port: u16, operations: Value) -> Vec<String> {
    let body = json!({ "operations": operations });
    let v = post_ok(port, "/v1/graphs/default/apply", body).await;
    v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn rows_of(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

fn text_of(v: &Value) -> String {
    v.as_str().unwrap_or_else(|| panic!("{v}")).to_owned()
}

async fn list_at(port: u16, kind: &str, revision: u64) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let mut offset = 0;
    loop {
        let target =
            format!("/v1/graphs/default/{kind}?revision={revision}&limit=4&offset={offset}");
        let page = get_ok(port, &target).await;
        assert_eq!(page["revision"], revision, "{page}");
        for row in rows_of(&page[kind]) {
            out.insert(text_of(&row["id"]), row);
        }
        let Some(next) = page["next_offset"].as_u64() else {
            return out;
        };
        offset = next;
    }
}

async fn full_load(port: u16) -> Held {
    let stats = get_ok(port, "/v1/graphs/default/stats").await;
    let revision = stats["revision"].as_u64().unwrap_or_default();
    Held {
        nodes: list_at(port, "nodes", revision).await,
        edges: list_at(port, "edges", revision).await,
        revision,
    }
}

async fn catch_up(port: u16, held: &mut Held) -> (BTreeMap<String, Value>, Vec<String>) {
    let mut changed = BTreeMap::new();
    let mut gone = Vec::new();
    let mut revision = String::new();
    for kind in ["nodes", "edges"] {
        let mut after = String::new();
        loop {
            let target = format!(
                "/v1/internal/graphs/default/changes?kind={kind}&since={}&limit=3{revision}{after}",
                held.revision
            );
            let page = get_ok(port, &target).await;
            revision = format!("&revision={}", page["revision"]);
            let copy = if kind == "nodes" {
                &mut held.nodes
            } else {
                &mut held.edges
            };
            for row in rows_of(&page[kind]) {
                changed.insert(text_of(&row["id"]), row.clone());
                copy.insert(text_of(&row["id"]), row);
            }
            for id in rows_of(&page["removed"]) {
                copy.remove(&text_of(&id));
                gone.push(text_of(&id));
            }
            let Some(next) = page["next_after"].as_str() else {
                assert_eq!(page["has_more"], false, "{page}");
                break;
            };
            after = format!("&after={next}");
        }
    }
    held.edges.retain(|_, e| {
        ![&e["from"], &e["to"], &e["properties"]["origin"]]
            .iter()
            .any(|id| id.as_str().is_some_and(|id| gone.iter().any(|g| g == id)))
    });
    let full = full_load(port).await;
    assert_eq!(held.nodes, full.nodes);
    assert_eq!(held.edges, full.edges);
    assert!(
        gone.iter()
            .all(|id| !full.nodes.contains_key(id) && !full.edges.contains_key(id))
    );
    held.revision = full.revision;
    (changed, gone)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_copy_plus_the_changes_equals_a_full_load() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let first = apply_ok(
        port,
        json!([
            {"op": "add_node", "ref_id": "t", "type": "turn", "properties": {"session": "s", "content": "cited turn"}},
            {"op": "add_node", "type": "turn", "properties": {"session": "s", "content": "turn that nothing cites"}},
            {"op": "add_node", "ref_id": "ann", "type": "person", "properties": {"name": "Ann"}},
            {"op": "add_node", "ref_id": "atlas", "type": "project", "properties": {"name": "Atlas"}},
            {"op": "add_edge", "type": "depends_on", "from": "ann", "to": "atlas"},
            {"op": "write", "ref_id": "queue", "content": "Atlas uses redis as its job queue", "category": "fact", "entity_ref": "Atlas", "structured_attributes": {"job_queue": "redis"}, "valid_at": "2026-01-01T00:00:00Z"},
            {"op": "write", "ref_id": "office", "content": "The Atlas office opens at eight", "category": "fact", "entity_ref": "office_hours"},
            {"op": "write", "ref_id": "secret", "content": "The Atlas vault is in room nine", "category": "fact", "entity_ref": "vault_room"},
            {"op": "add_edge", "type": "source", "from": "secret", "to": "t"},
            {"op": "add_edge", "type": "co_occurs", "from": "queue", "to": "office"}
        ]),
    )
    .await;
    let (person, depends_on, queue, office, secret) =
        (&first[2], &first[4], &first[5], &first[6], &first[7]);

    let mut held = full_load(port).await;
    assert!(!held.nodes.is_empty() && !held.edges.is_empty());
    let (changed, gone) = catch_up(port, &mut held).await;
    assert!(changed.is_empty() && gone.is_empty());

    let start = held.revision;
    let written = apply_ok(
        port,
        json!([
            {"op": "write", "content": "Atlas ships on Fridays", "category": "fact", "entity_ref": "Atlas"},
            {"op": "write", "content": "Atlas stores its files in Lisbon", "category": "fact", "entity_ref": "file_store"}
        ]),
    )
    .await;
    assert_eq!(list_at(port, "nodes", start).await, held.nodes);
    assert_eq!(list_at(port, "edges", start).await, held.edges);
    let (changed, _) = catch_up(port, &mut held).await;
    assert!(written.iter().all(|id| changed.contains_key(id)));

    let newer = apply_ok(
        port,
        json!([
            {"op": "write", "content": "Atlas uses postgres as its job queue", "category": "fact", "entity_ref": "Atlas", "structured_attributes": {"job_queue": "postgres"}, "valid_at": "2026-06-01T00:00:00Z", "condition": "supersede_by_key"}
        ]),
    )
    .await;
    let (changed, gone) = catch_up(port, &mut held).await;
    assert_eq!(
        changed[queue]["properties"]["supersededBy"], newer[0],
        "{changed:?}"
    );
    assert!(changed[queue]["invalid_at"].is_string(), "{changed:?}");
    assert!(!gone.contains(queue));

    apply_ok(
        port,
        json!([{"op": "retract", "target_id": office, "cause": "direct", "reason": "it closed"}]),
    )
    .await;
    let (changed, gone) = catch_up(port, &mut held).await;
    assert!(changed[office]["invalid_at"].is_string(), "{changed:?}");
    assert!(!gone.contains(office));

    apply_ok(
        port,
        json!([{"op": "set_edge", "id": depends_on, "type": "depends_on", "from": person, "to": first[3], "properties": {"role": "lead"}}]),
    )
    .await;
    let (changed, _) = catch_up(port, &mut held).await;
    assert_eq!(changed[depends_on]["properties"]["role"], "lead");

    let target = format!("/v1/graphs/default/nodes/{secret}");
    let (st, v, _) = req(port, "DELETE", &target, None, None).await;
    assert_eq!(st, 200, "{v}");
    let (_, gone) = catch_up(port, &mut held).await;
    assert!(gone.contains(secret));

    for end in [".", "!", ""] {
        apply_ok(
            port,
            json!([{"op": "write", "content": format!("The team moves to Berlin on Monday{end}"), "category": "fact", "entity_ref": "team_move"}]),
        )
        .await;
    }
    catch_up(port, &mut held).await;
    let merged = post_ok(port, "/v1/internal/graphs/default/consolidate", json!({})).await;
    assert_eq!(merged["duplicateClustersMerged"], 1, "{merged}");
    let (changed, _) = catch_up(port, &mut held).await;
    assert!(!changed.is_empty());

    let cleaned = post_ok(port, "/v1/graphs/default/gc", json!({"dry_run": false})).await;
    assert_eq!(cleaned["co_occurs_edges_removed"], 1, "{cleaned}");
    let (_, gone) = catch_up(port, &mut held).await;
    assert!(gone.contains(&first[1]) && gone.contains(&first[9]));

    apply_ok(
        port,
        json!([{"op": "close_node", "id": person}, {"op": "add_node", "type": "person", "properties": {"name": "Bob"}}]),
    )
    .await;
    let (_, gone) = catch_up(port, &mut held).await;
    assert!(gone.contains(person) && gone.contains(depends_on));

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_erased_between_two_pages_of_changes_hides_no_other_node() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let people: Vec<Value> = (0..5)
        .map(|n| json!({"op": "add_node", "type": "person", "properties": {"name": format!("Person {n}")}}))
        .collect();
    let mut ids = apply_ok(port, json!(people)).await;
    ids.sort();

    let base = "/v1/internal/graphs/default/changes?since=0&limit=2";
    let first = get_ok(port, base).await;
    let mut seen: Vec<String> = rows_of(&first["nodes"])
        .iter()
        .map(|n| text_of(&n["id"]))
        .collect();
    assert_eq!(seen, ids[..2]);
    let target = format!("/v1/graphs/default/nodes/{}", ids[0]);
    let (st, v, _) = req(port, "DELETE", &target, None, None).await;
    assert_eq!(st, 200, "{v}");

    let mut page = first;
    while page["has_more"] == true {
        let after = seen.last().unwrap_or_else(|| panic!("{page}"));
        assert_eq!(page["next_after"], json!(after));
        page = get_ok(
            port,
            &format!("{base}&revision={}&after={after}", page["revision"]),
        )
        .await;
        assert!(page["nodes"].as_array().is_some_and(|n| !n.is_empty()));
        seen.extend(rows_of(&page["nodes"]).iter().map(|n| text_of(&n["id"])));
        assert!(seen.len() <= ids.len(), "{seen:?}");
    }
    assert_eq!(seen, ids);
    assert!(page.get("next_after").is_none(), "{page}");

    live.stop().await;
}
