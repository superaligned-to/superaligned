#![recursion_limit = "256"]

use bfm_engine::core::access::token_hash;
use bfm_engine::core::compat::Env;
use bfm_engine::server::boot::{BootOpts, Booted, boot};
use bfm_engine::service::config::parse_config;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("graph-projections-");
    extra["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
    extra["storage_driver"] = json!("postgres");
    extra["database_url"] = Value::String(dir.database_url());
    extra["embedding_driver"] = json!("none");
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

#[tokio::test(flavor = "multi_thread")]
async fn projections_version_isolate_and_resolve_deterministically_per_revision() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    for name in ["proj_a", "proj_b"] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "ontology": "none"})),
            None,
        )
        .await;
        assert_eq!(st, 201, "{v}");
    }

    // Revision 1 on proj_a: two people and one project, plus edges.
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/proj_a/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "p1",
                    "type": "person",
                    "properties": {"name": "Ada"},
                    "valid_at": "2024-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "p2",
                    "type": "person",
                    "properties": {"name": "Bob"},
                    "valid_at": "2024-01-01T00:00:00Z",
                    "invalid_at": "2024-06-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "pr1",
                    "type": "project",
                    "properties": {"title": "Core"}
                },
                {
                    "op": "add_edge",
                    "type": "knows",
                    "from": "p1",
                    "to": "p2",
                    "valid_at": "2024-02-01T00:00:00Z"
                },
                {
                    "op": "add_edge",
                    "type": "works_on",
                    "from": "p1",
                    "to": "pr1",
                    "valid_at": "2024-03-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let rev1 = m1["revision"].as_i64().unwrap_or(0);
    assert!(rev1 >= 1);

    // Revision 2 on proj_a: add a third person and another edge.
    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/proj_a/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "p3",
                    "type": "person",
                    "properties": {"name": "Cam"},
                    "valid_at": "2025-01-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m2}");
    let rev2 = m2["revision"].as_i64().unwrap_or(0);
    assert!(rev2 > rev1);

    // Validation refuses expression weights, negative weights, bad temporal bounds, and bad names.
    for bad in [
        json!({"definition": {"node_types": ["person"], "edge_types": {"knows": "2 * x"}}}),
        json!({"definition": {"node_types": ["person"], "edge_types": {"knows": -1.0}}}),
        json!({"definition": {"node_types": [], "edge_types": {"knows": 1.0}}}),
        json!({"definition": {"node_types": ["person"], "temporal": {"kind": "within", "from": "2025-01-01", "to": "2024-01-01"}}}),
        json!({"definition": {"node_types": ["person"]}, "extra": true}),
    ] {
        let (st, _, _) = req(
            port,
            "PUT",
            "/v1/graphs/proj_a/projections/people",
            Some(&bad),
            None,
        )
        .await;
        assert_eq!(st, 400, "{bad}");
    }
    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/proj_a/projections/Bad-Name",
        Some(&json!({"node_types": ["person"]})),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // PUT creates v1 (201), re-PUT with same definition (even int vs float) returns 200 without new version.
    let def1 = json!({
        "definition": {
            "node_types": ["person"],
            "edge_types": { "knows": 2, "works_on": 5 }
        }
    });
    let (st, v1, _) = req(
        port,
        "PUT",
        "/v1/graphs/proj_a/projections/people",
        Some(&def1),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v1}");
    assert_eq!(v1["version"], 1);
    assert_eq!(v1["definition"]["temporal"]["kind"], "any");

    let (st, v1_again, _) = req(
        port,
        "PUT",
        "/v1/graphs/proj_a/projections/people",
        Some(&json!({
            "node_types": ["person"],
            "edge_types": { "knows": 2.0, "works_on": 5.0 },
            "temporal": { "kind": "any" }
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{v1_again}");
    assert_eq!(v1_again["version"], 1);

    // PUT updated definition (with temporal as_of) creates v2 (201).
    let (st, v2, _) = req(
        port,
        "PUT",
        "/v1/graphs/proj_a/projections/people",
        Some(&json!({
            "node_types": ["person", "project"],
            "edge_types": { "knows": 1.25, "works_on": 3.5 },
            "temporal": { "kind": "as_of", "at": "2024-04-01T00:00:00Z" }
        })),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v2}");
    assert_eq!(v2["version"], 2);

    // proj_b does not see proj_a's projections.
    let (st, list_b, _) = req(port, "GET", "/v1/graphs/proj_b/projections", None, None).await;
    assert_eq!(st, 200, "{list_b}");
    assert_eq!(list_b["projections"].as_array().map(Vec::len), Some(0));

    // Resolve v1 at rev1 twice -> identical nodes, weighted edges, and digest;
    // works_on edge is dropped because `project` is not in v1's node_types.
    let (st, res1a, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_a/projections/people/resolve?version=1&revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{res1a}");
    assert_eq!(res1a["nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(res1a["edges"].as_array().map(Vec::len), Some(1));
    assert_eq!(res1a["edges"][0]["type"], "knows");
    assert_eq!(res1a["edges"][0]["weight"], 2.0);

    let (st, res1b, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_a/projections/people/resolve?version=1&revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{res1b}");
    assert_eq!(res1a, res1b);

    // Resolve v1 at rev2 includes p3 (3 person nodes).
    let (st, res_rev2, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_a/projections/people/resolve?version=1&revision={rev2}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{res_rev2}");
    assert_eq!(res_rev2["nodes"].as_array().map(Vec::len), Some(3));
    assert_ne!(res_rev2["digest"], res1a["digest"]);

    // Resolve v2 (as_of 2024-04-01) at rev2 keeps all 3 rev1 nodes (p1, p2, pr1) and both edges, excludes p3 (starts 2025).
    let (st, res_v2, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_a/projections/people/resolve?revision={rev2}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{res_v2}");
    assert_eq!(res_v2["version"], 2);
    assert_eq!(res_v2["nodes"].as_array().map(Vec::len), Some(3));
    assert_eq!(res_v2["edges"].as_array().map(Vec::len), Some(2));

    // Revision ahead of current graph returns 400.
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/proj_a/projections/people/resolve?revision=9999",
        None,
        None,
    )
    .await;
    assert_eq!(st, 400);

    // History lists both versions oldest first.
    let (st, hist, _) = req(
        port,
        "GET",
        "/v1/graphs/proj_a/projections/people/versions",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{hist}");
    assert_eq!(hist["versions"].as_array().map(Vec::len), Some(2));
    assert_eq!(hist["versions"][0]["version"], 1);
    assert_eq!(hist["versions"][1]["version"], 2);

    // DELETE retires live version, keeps numbered v1 readable and resolvable.
    let (st, del, _) = req(
        port,
        "DELETE",
        "/v1/graphs/proj_a/projections/people",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{del}");
    assert_eq!(del["deleted"], true);

    let (st, _, _) = req(
        port,
        "DELETE",
        "/v1/graphs/proj_a/projections/people",
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/proj_a/projections/people",
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    let (st, old_v1, _) = req(
        port,
        "GET",
        "/v1/graphs/proj_a/projections/people?version=1",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{old_v1}");
    assert_eq!(old_v1["version"], 1);

    let (st, res1_after_del, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_a/projections/people/resolve?version=1&revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{res1_after_del}");
    assert_eq!(res1_after_del, res1a);

    // Deletion tombstone version cannot be resolved.
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/proj_a/projections/people/resolve?version=3",
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    for name in ["proj_a", "proj_b"] {
        let _ = req(port, "DELETE", &format!("/v1/graphs/{name}"), None, None).await;
    }
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn projection_routes_enforce_read_and_ontology_admin_scopes_per_graph() {
    let admin_tok = "adm-1111111111111111111111111111111111111111";
    let read_a_tok = "rda-2222222222222222222222222222222222222222";
    let write_a_tok = "wra-3333333333333333333333333333333333333333";
    let onto_a_tok = "ona-4444444444444444444444444444444444444444";

    let cfg = json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada", "disabled": false},
            {"id": "bob", "kind": "user", "name": "Bob", "disabled": false},
        ],
        "tokens": [
            {
                "id": "ada-admin",
                "user": "ada",
                "hash": token_hash(admin_tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "ontology-admin", "erase"]},
                "revoked": false,
            },
            {
                "id": "bob-read-a",
                "user": "bob",
                "hash": token_hash(read_a_tok),
                "catalog": [],
                "grants": {"scope_a": ["read"]},
                "revoked": false,
            },
            {
                "id": "bob-write-a",
                "user": "bob",
                "hash": token_hash(write_a_tok),
                "catalog": [],
                "grants": {"scope_a": ["read", "write"]},
                "revoked": false,
            },
            {
                "id": "bob-onto-a",
                "user": "bob",
                "hash": token_hash(onto_a_tok),
                "catalog": [],
                "grants": {"scope_a": ["ontology-admin"]},
                "revoked": false,
            },
        ],
    });
    let (live, _dir) = start(cfg).await;
    let port = live.port();

    for name in ["scope_a", "scope_b"] {
        let (st, v, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "ontology": "none"})),
            Some(admin_tok),
        )
        .await;
        assert_eq!(st, 201, "{v}");
    }

    let def = json!({
        "definition": {
            "node_types": ["person"],
            "edge_types": { "knows": 1.0 }
        }
    });

    // read-only and write-without-ontology-admin get 403 on PUT & DELETE on scope_a.
    for tok in [read_a_tok, write_a_tok] {
        let (st, _, _) = req(
            port,
            "PUT",
            "/v1/graphs/scope_a/projections/p1",
            Some(&def),
            Some(tok),
        )
        .await;
        assert_eq!(st, 403);
        let (st, _, _) = req(
            port,
            "DELETE",
            "/v1/graphs/scope_a/projections/p1",
            None,
            Some(tok),
        )
        .await;
        assert_eq!(st, 403);
    }

    // ontology-admin on scope_a CAN PUT (and DELETE), CANNOT GET (needs read), CANNOT touch scope_b.
    let (st, created, _) = req(
        port,
        "PUT",
        "/v1/graphs/scope_a/projections/p1",
        Some(&def),
        Some(onto_a_tok),
    )
    .await;
    assert_eq!(st, 201, "{created}");
    assert_eq!(created["created_by"], "bob");

    for path in [
        "/v1/graphs/scope_a/projections",
        "/v1/graphs/scope_a/projections/p1",
        "/v1/graphs/scope_a/projections/p1/versions",
        "/v1/graphs/scope_a/projections/p1/resolve",
    ] {
        let (st, _, _) = req(port, "GET", path, None, Some(onto_a_tok)).await;
        assert_eq!(st, 403, "{path}");
    }
    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/scope_b/projections/p1",
        Some(&def),
        Some(onto_a_tok),
    )
    .await;
    assert_eq!(st, 403);

    // read-only on scope_a CAN read all 4 GET projection routes on scope_a, gets 403 on scope_b.
    for path in [
        "/v1/graphs/scope_a/projections",
        "/v1/graphs/scope_a/projections/p1",
        "/v1/graphs/scope_a/projections/p1/versions",
        "/v1/graphs/scope_a/projections/p1/resolve",
    ] {
        let (st, _, _) = req(port, "GET", path, None, Some(read_a_tok)).await;
        assert_eq!(st, 200, "{path}");
    }
    for path in [
        "/v1/graphs/scope_b/projections",
        "/v1/graphs/scope_b/projections/p1",
        "/v1/graphs/scope_b/projections/p1/versions",
        "/v1/graphs/scope_b/projections/p1/resolve",
    ] {
        let (st, _, _) = req(port, "GET", path, None, Some(read_a_tok)).await;
        assert_eq!(st, 403, "{path}");
    }

    // ontology-admin on scope_a CAN DELETE p1 on scope_a.
    let (st, _, _) = req(
        port,
        "DELETE",
        "/v1/graphs/scope_a/projections/p1",
        None,
        Some(onto_a_tok),
    )
    .await;
    assert_eq!(st, 200);

    for name in ["scope_a", "scope_b"] {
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
async fn projection_routes_screen_never_store_and_erase_omits_nodes() {
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let (live, _dir) = start(json!({"never_store_patterns": ["top_secret_proj"]})).await;
    let port = live.port();

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "proj_sec", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    // 1. Never-store rejects projection name or definition before persisting.
    for (name, def) in [
        (
            "top_secret_proj",
            json!({"node_types": ["person"], "edge_types": {}, "temporal": {"kind": "any"}}),
        ),
        (
            "valid_name",
            json!({"node_types": [secret], "edge_types": {}, "temporal": {"kind": "any"}}),
        ),
        (
            "valid_name_2",
            json!({"node_types": ["person"], "edge_types": {"top_secret_proj": 1.0}, "temporal": {"kind": "any"}}),
        ),
    ] {
        let (st, resp, _) = req(
            port,
            "PUT",
            &format!("/v1/graphs/proj_sec/projections/{name}"),
            Some(&def),
            None,
        )
        .await;
        assert_eq!(
            st, 400,
            "projection {name} {def} must refuse never-store: {resp}"
        );
    }
    let (st, list_p, _) = req(port, "GET", "/v1/graphs/proj_sec/projections", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(list_p["projections"], json!([]));

    // 2. Seed person nodes, edge, and memory node, save projection, then erase node and memory.
    let (st, mut_res, _) = req(
        port,
        "POST",
        "/v1/graphs/proj_sec/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "p1", "type": "person", "properties": {"name": "Ada"}},
                {"op": "add_node", "ref_id": "p2", "type": "person", "properties": {"name": "Bob"}},
                {"op": "add_edge", "type": "knows", "from": "p1", "to": "p2", "properties": {}},
                {"op": "write", "content": "Stored fact node", "category": "fact"}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{mut_res}");
    let rev1 = mut_res["revision"].as_i64().unwrap_or(0);
    let p1 = mut_res["results"][0]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let p2 = mut_res["results"][1]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let mem_id = mut_res["results"][3]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (st, _, _) = req(
        port,
        "PUT",
        "/v1/graphs/proj_sec/projections/full_sub",
        Some(&json!({
            "node_types": ["person", "fact"],
            "edge_types": {"knows": 1.0},
            "temporal": {"kind": "any"}
        })),
        None,
    )
    .await;
    assert_eq!(st, 201);

    let (st, before, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/proj_sec/projections/full_sub/resolve?revision={rev1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{before}");
    assert_eq!(
        before["nodes"].as_array().map(Vec::len),
        Some(3),
        "{before}"
    );
    assert_eq!(
        before["edges"].as_array().map(Vec::len),
        Some(1),
        "{before}"
    );

    for id in [&p2, &mem_id] {
        let (st, er, _) = req(
            port,
            "DELETE",
            &format!("/v1/graphs/proj_sec/nodes/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(st, 200, "{er}");
    }

    for suffix in [format!("?revision={rev1}"), String::new()] {
        let (st, after, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/proj_sec/projections/full_sub/resolve{suffix}"),
            None,
            None,
        )
        .await;
        assert_eq!(st, 200, "{after}");
        let node_ids: Vec<&str> = after["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["id"].as_str())
            .collect();
        assert_eq!(node_ids, vec![p1.as_str()], "{after}");
        assert_eq!(after["edges"], json!([]), "{after}");
    }

    live.stop().await;
}
