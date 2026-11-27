#![recursion_limit = "256"]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bfm_core::access::{Access, GraphName, Read, token_hash};
use bfm_core::compat::Env;
use bfm_core::graph::types::{Edge, Node};
use bfm_server::boot::{BootOpts, Booted, boot};
use bfm_service::config::parse_config;
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::service::{
    Clock, CommunityQuotas, CommunityRunRequest, MemoryService, ServiceDeps,
};
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("communities-");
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
async fn community_runs_idempotent_hierarchy_evolution_erase_and_no_canonical_writes() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, v, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "cm_a", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{v}");

    // Build two 3-node cliques connected by a single bridge edge.
    let mut ops = Vec::new();
    for i in 1..=6 {
        ops.push(json!({
            "op": "add_node",
            "ref_id": format!("p{i}"),
            "type": "person",
            "properties": {"name": format!("Person {i}")}
        }));
    }
    // Clique 1: p1-p2-p3, Clique 2: p4-p5-p6, Bridge: p3-p4
    for (a, b) in [
        ("p1", "p2"),
        ("p2", "p3"),
        ("p1", "p3"),
        ("p4", "p5"),
        ("p5", "p6"),
        ("p4", "p6"),
        ("p3", "p4"),
    ] {
        ops.push(json!({
            "op": "add_edge",
            "type": "knows",
            "from": a,
            "to": b
        }));
    }
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_a/mutate",
        Some(&json!({"operations": ops})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let p1_id = m1["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!p1_id.is_empty(), "{m1}");

    // Define a named projection `social`.
    let (st, proj, _) = req(
        port,
        "PUT",
        "/v1/graphs/cm_a/projections/social",
        Some(&json!({
            "definition": {
                "node_types": ["person"],
                "edge_types": { "knows": 1.0 },
                "temporal": { "kind": "any" }
            }
        })),
        None,
    )
    .await;
    assert_eq!(st, 201, "{proj}");

    // Snapshot canonical nodes and edges before running communities.
    let (st, nodes_before, _) = req(port, "GET", "/v1/graphs/cm_a/nodes", None, None).await;
    assert_eq!(st, 200);
    let (st, edges_before, _) = req(port, "GET", "/v1/graphs/cm_a/edges", None, None).await;
    assert_eq!(st, 200);

    // 1. Run community detection (201 Created).
    let (st, run1, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_a/communities/runs",
        Some(&json!({"projection": "social", "resolution": 1.0, "seed": 42})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{run1}");
    assert_eq!(run1["cached"], json!(false));
    assert_eq!(run1["projection"], json!("social"));
    assert_eq!(run1["projection_version"], json!(1));
    assert_eq!(run1["node_count"], json!(6));
    assert_eq!(run1["edge_count"], json!(7));
    let run1_id = run1["id"].as_str().unwrap_or_default().to_owned();
    assert!(run1_id.starts_with("cmr_"));

    // 2. Idempotent repeat returns 200 with cached=true and the exact same id.
    let (st, run1_again, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_a/communities/runs",
        Some(&json!({"projection": "social", "resolution": 1.0, "seed": 42})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{run1_again}");
    assert_eq!(run1_again["cached"], json!(true));
    assert_eq!(run1_again["id"], json!(run1_id));
    assert_eq!(run1_again["run_key"], run1["run_key"]);

    // 3. Canonical nodes and edges are completely untouched.
    let (st, nodes_after, _) = req(port, "GET", "/v1/graphs/cm_a/nodes", None, None).await;
    assert_eq!(st, 200);
    let (st, edges_after, _) = req(port, "GET", "/v1/graphs/cm_a/edges", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(nodes_before, nodes_after);
    assert_eq!(edges_before, edges_after);

    // 4. List runs, get run, get levels, get members.
    let (st, list, _) = req(port, "GET", "/v1/graphs/cm_a/communities/runs", None, None).await;
    assert_eq!(st, 200, "{list}");
    assert_eq!(list["runs"].as_array().map(Vec::len), Some(1));

    let (st, got, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{got}");
    assert_eq!(got["id"], json!(run1_id));

    let (st, levels, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}/levels"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{levels}");
    let lvl_arr = levels["levels"].as_array().unwrap_or_else(|| panic!("{levels}"));
    assert!(!lvl_arr.is_empty());

    let (st, members, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}/members"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{members}");
    assert_eq!(members["members"].as_array().map(Vec::len), Some(6));

    // Filter members by node_id returns membership across all levels.
    let (st, node_members, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}/members?node_id={p1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{node_members}");
    assert_eq!(
        node_members["members"].as_array().map(Vec::len),
        Some(lvl_arr.len())
    );

    // 5. Mutate graph: add a new isolated 2-node clique (p7, p8) -> new revision.
    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_a/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "p7", "type": "person", "properties": {"name": "P7"}},
                {"op": "add_node", "ref_id": "p8", "type": "person", "properties": {"name": "P8"}},
                {"op": "add_edge", "type": "knows", "from": "p7", "to": "p8"}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m2}");

    let (st, run2, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_a/communities/runs",
        Some(&json!({"projection": "social", "resolution": 1.0, "seed": 42})),
        None,
    )
    .await;
    assert_eq!(st, 201, "{run2}");
    let run2_id = run2["id"].as_str().unwrap_or_default().to_owned();
    assert_ne!(run1_id, run2_id);
    assert_eq!(run2["node_count"], json!(8));

    // 6. Query evolution between run1 and run2.
    let (st, evo, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/evolution?from={run1_id}&to={run2_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{evo}");
    assert_eq!(evo["shared_node_count"], json!(6));
    assert_eq!(evo["added_nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(evo["removed_nodes"].as_array().map(Vec::len), Some(0));
    let events = evo["events"].as_array().unwrap_or_else(|| panic!("{evo}"));
    assert!(events.iter().any(|e| e["kind"] == json!("born")), "{evo}");

    // 7. Erase node p1 -> p1 is removed from stored memberships in both runs.
    let (st, erased, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/cm_a/nodes/{p1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{erased}");

    for rid in [&run1_id, &run2_id] {
        let (st, after_erase, _) = req(
            port,
            "GET",
            &format!("/v1/graphs/cm_a/communities/runs/{rid}/members?node_id={p1_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(st, 200, "{after_erase}");
        assert_eq!(after_erase["members"].as_array().map(Vec::len), Some(0));
    }

    // 8. Delete run1 -> 200, subsequent GET -> 404.
    let (st, del, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{del}");
    assert_eq!(del["deleted"], json!(true));

    let (st, _, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/cm_a/communities/runs/{run1_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 404);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn community_routes_enforce_per_graph_scopes() {
    let admin_tok = "adm-1111111111111111111111111111111111111111";
    let read_a_tok = "rda-2222222222222222222222222222222222222222";
    let write_a_tok = "wra-3333333333333333333333333333333333333333";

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
                "grants": {"cm_scope_a": ["read"]},
                "revoked": false,
            },
            {
                "id": "bob-write-a",
                "user": "bob",
                "hash": token_hash(write_a_tok),
                "catalog": [],
                "grants": {"cm_scope_a": ["read", "write"]},
                "revoked": false,
            },
        ],
    });
    let (live, _dir) = start(cfg).await;
    let port = live.port();

    for name in ["cm_scope_a", "cm_scope_b"] {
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

    // Read token on cm_scope_a can create/list/read runs on cm_scope_a.
    let (st, run_a, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_scope_a/communities/runs",
        Some(&json!({"seed": 1})),
        Some(read_a_tok),
    )
    .await;
    assert_eq!(st, 201, "{run_a}");
    let run_a_id = run_a["id"].as_str().unwrap_or_default().to_owned();

    // Read-only token cannot DELETE on cm_scope_a (403).
    let (st, _, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/cm_scope_a/communities/runs/{run_a_id}"),
        None,
        Some(read_a_tok),
    )
    .await;
    assert_eq!(st, 403);

    // Read token on cm_scope_a gets 403 on cm_scope_b.
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/cm_scope_b/communities/runs",
        None,
        Some(read_a_tok),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/cm_scope_b/communities/runs",
        Some(&json!({"seed": 1})),
        Some(read_a_tok),
    )
    .await;
    assert_eq!(st, 403);

    // Write token on cm_scope_a can DELETE on cm_scope_a, still 403 on cm_scope_b.
    let (st, _, _) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/cm_scope_a/communities/runs/{run_a_id}"),
        None,
        Some(write_a_tok),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _, _) = req(
        port,
        "GET",
        "/v1/graphs/cm_scope_b/communities/runs",
        None,
        Some(write_a_tok),
    )
    .await;
    assert_eq!(st, 403);

    live.stop().await;
}

#[tokio::test]
async fn community_quotas_and_cooperative_cancellation() {
    let dir = temp_dir("communities-quota-");
    let raw = json!({"data_dir": dir.path(), "default_ontology": "none"});
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e:?}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));

    // Seed two nodes and an edge.
    let n_a = svc
        .storage()
        .add_node(Node {
            kind: "person".into(),
            ..Node::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let n_b = svc
        .storage()
        .add_node(Node {
            kind: "person".into(),
            ..Node::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = svc
        .storage()
        .add_edge(Edge {
            kind: "knows".into(),
            from: n_a.id,
            to: n_b.id,
            ..Edge::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let access = Access::full("embedded");
    let graph = GraphName::default();
    let read = access.permit::<Read>(&graph).unwrap_or_else(|e| panic!("{e}"));

    // 1. Cooperative cancellation via pre-signalled flag.
    let cancel = Arc::new(AtomicBool::new(true));
    let err = match svc
        .run_communities_with_cancel(
            read,
            CommunityRunRequest {
                seed: Some(99),
                ..CommunityRunRequest::default()
            },
            Some(cancel),
        )
        .await
    {
        Err(e) => e,
        Ok(v) => panic!("expected cancel error, got {v:?}"),
    };
    assert!(
        matches!(err, Fault::Service(ref e) if e.code == ServiceCode::Unavailable),
        "expected Unavailable on cancel, got {err:?}"
    );

    // 2. Storage quota (max_stored_runs = 1).
    svc.set_community_quotas(CommunityQuotas {
        max_concurrent_runs: 2,
        max_stored_runs: 1,
        max_stored_memberships: 100,
    });
    let r1 = svc
        .run_communities(
            read,
            CommunityRunRequest {
                seed: Some(1),
                ..CommunityRunRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(r1.created);

    // Idempotent repeat of seed=1 still succeeds even when storage quota is full.
    let r1_cached = svc
        .run_communities(
            read,
            CommunityRunRequest {
                seed: Some(1),
                ..CommunityRunRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!r1_cached.created);

    // Different seed=2 hits storage quota (TooLarge).
    let err = match svc
        .run_communities(
            read,
            CommunityRunRequest {
                seed: Some(2),
                ..CommunityRunRequest::default()
            },
        )
        .await
    {
        Err(e) => e,
        Ok(v) => panic!("expected TooLarge, got {v:?}"),
    };
    assert!(
        matches!(err, Fault::Service(ref e) if e.code == ServiceCode::TooLarge),
        "expected TooLarge on run quota, got {err:?}"
    );

    // 3. Concurrency quota (max_concurrent_runs = 0) rejects new runs with RateLimited.
    svc.set_community_quotas(CommunityQuotas {
        max_concurrent_runs: 0,
        max_stored_runs: 10,
        max_stored_memberships: 100,
    });
    let err = match svc
        .run_communities(
            read,
            CommunityRunRequest {
                seed: Some(3),
                ..CommunityRunRequest::default()
            },
        )
        .await
    {
        Err(e) => e,
        Ok(v) => panic!("expected RateLimited, got {v:?}"),
    };
    assert!(
        matches!(err, Fault::Service(ref e) if e.code == ServiceCode::RateLimited),
        "expected RateLimited on concurrency quota, got {err:?}"
    );
}
