#![recursion_limit = "256"]

use bfm_engine::core::access::token_hash;
use bfm_engine::core::compat::Env;
use bfm_engine::server::boot::{BootOpts, Booted, boot};
use bfm_engine::service::config::parse_config;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("graph-algo-routes-");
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
    let mut headers = vec![json!(["Host", host])];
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
async fn traverse_paths_and_pagerank_honor_filters_weights_caps_validity_and_revisions() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    // Create a schemaless graph so we can mix edge types, weights, and intervals freely.
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "algo_g", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    // Revision 1: build graph
    // a -> b (knows, w=0.5) -> d (knows, w=0.5)
    // a -> c (works_on, w=0.9) -> d (works_on, w=0.9)
    // a -> e (links, w=1.0) -> f (links, w=1.0) -> g (links, w=1.0) -> d (links, w=1.0)
    // a -> expired_node (knows) [expired_node invalid at 2026-01-01]
    // a -> d (stale_direct, invalid at 2026-01-01)
    let (st, m1, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "a", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "b", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "c", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "d", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "e", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "f", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {"op": "add_node", "ref_id": "g", "type": "entity", "valid_at": "2025-01-01T00:00:00Z"},
                {
                    "op": "add_node",
                    "ref_id": "expired",
                    "type": "entity",
                    "valid_at": "2025-01-01T00:00:00Z",
                    "invalid_at": "2026-01-01T00:00:00Z"
                },
                {"op": "add_edge", "type": "knows", "from": "a", "to": "b", "properties": {"weight": 0.5}},
                {"op": "add_edge", "type": "knows", "from": "b", "to": "d", "properties": {"weight": 0.5}},
                {"op": "add_edge", "type": "works_on", "from": "a", "to": "c", "properties": {"weight": 0.9}},
                {"op": "add_edge", "type": "works_on", "from": "c", "to": "d", "properties": {"weight": 0.9}},
                {"op": "add_edge", "type": "links", "from": "a", "to": "e", "properties": {"weight": 1.0}},
                {"op": "add_edge", "type": "links", "from": "e", "to": "f", "properties": {"weight": 1.0}},
                {"op": "add_edge", "type": "links", "from": "f", "to": "g", "properties": {"weight": 1.0}},
                {"op": "add_edge", "type": "links", "from": "g", "to": "d", "properties": {"weight": 1.0}},
                {"op": "add_edge", "type": "knows", "from": "a", "to": "expired"},
                {
                    "op": "add_edge",
                    "type": "stale_direct",
                    "from": "a",
                    "to": "d",
                    "valid_at": "2025-01-01T00:00:00Z",
                    "invalid_at": "2026-01-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let rev1 = m1["revision"].as_i64().unwrap_or(0);
    let id_of = |idx: usize| m1["results"][idx]["id"].as_str().unwrap_or("").to_owned();
    let (a, b, c, d, _e, _f, _g, expired) = (
        id_of(0),
        id_of(1),
        id_of(2),
        id_of(3),
        id_of(4),
        id_of(5),
        id_of(6),
        id_of(7),
    );

    // 1. Traversal with edge_types filter, per-type weights, zero weight, direction, caps, and as_of
    let (st, tr_knows, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [a],
            "edge_types": ["knows"],
            "as_of": "2026-06-01T00:00:00Z",
            "max_hops": 3
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_knows}");
    let hit_ids: Vec<&str> = tr_knows["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits"))
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(hit_ids.contains(&b.as_str()));
    assert!(hit_ids.contains(&d.as_str()));
    assert!(!hit_ids.contains(&c.as_str()), "works_on was filtered out");
    assert!(
        !hit_ids.contains(&expired.as_str()),
        "expired node must not appear at 2026-06-01"
    );

    // At as_of=2025-06-01, `expired` IS valid and reached!
    let (st, tr_past, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [a],
            "edge_types": ["knows"],
            "as_of": "2025-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_past}");
    let past_ids: Vec<&str> = tr_past["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits"))
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(past_ids.contains(&expired.as_str()));

    // Per-type weights + 0.0 disables a type even with min_score=0.0
    let (st, tr_zero, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [{"id": a, "score": 1.0}],
            "edge_weights": {"works_on": 0.0, "links": 0.0, "knows": 0.8},
            "min_score": 0.0,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_zero}");
    let zero_ids: Vec<&str> = tr_zero["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits"))
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(zero_ids.contains(&b.as_str()));
    assert!(!zero_ids.contains(&c.as_str()));

    // Direction: incoming from d reaches b, c, g (with default current time)
    let (st, tr_in, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [d],
            "direction": "incoming",
            "edge_types": ["knows"],
            "max_hops": 1
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_in}");
    let in_ids: Vec<&str> = tr_in["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits"))
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(in_ids.contains(&b.as_str()));
    assert!(!in_ids.contains(&a.as_str()));

    // Edge cap stops walk early and reports telemetry.stopped_by_max_edges
    let (st, tr_capped, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [a],
            "max_edges": 1,
            "max_hops": 4
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_capped}");
    assert_eq!(tr_capped["telemetry"]["stopped_by_max_edges"], true);
    assert_eq!(tr_capped["telemetry"]["edges_walked"], 1);

    // Expired seed returns empty hits (honoring validity)
    let (st, tr_exp_seed, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({
            "seeds": [expired],
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{tr_exp_seed}");
    assert_eq!(tr_exp_seed["hits"].as_array().map(Vec::len), Some(0));

    // 2. Shortest paths:
    // At 2026-06-01, stale_direct (a->d) is invalid; fewest hops is 2 (a-b-d vs a-c-d);
    // a-c-d wins tie-break because 0.9*0.9 = 0.81 > 0.5*0.5 = 0.25.
    let (st, p_now, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_now}");
    assert_eq!(p_now["found"], true);
    assert_eq!(p_now["path"]["nodes"], json!([a, c, d]));
    assert_eq!(p_now["path"]["via"], json!(["works_on", "works_on"]));
    assert_eq!(p_now["path"]["hops"], 2);
    let score = p_now["path"]["score"].as_f64().unwrap_or(0.0);
    assert!((score - 0.81).abs() < 1e-9, "score={score}");

    // At 2025-06-01, stale_direct (a->d) IS valid so 1-hop direct wins!
    let (st, p_past, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "as_of": "2025-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_past}");
    assert_eq!(p_past["found"], true);
    assert_eq!(p_past["path"]["nodes"], json!([a, d]));
    assert_eq!(p_past["path"]["hops"], 1);

    // Filter edge_types to `links` (4 hops a-e-f-g-d) with max_hops=3 -> unreachable
    let (st, p_short, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "edge_types": ["links"],
            "max_hops": 3,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_short}");
    assert_eq!(p_short["found"], false);
    assert_eq!(p_short["reason"], "unreachable");

    // Budget spent when max_edges=1 on multi-hop path
    let (st, p_budget, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "edge_types": ["knows"],
            "max_edges": 1,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_budget}");
    assert_eq!(p_budget["found"], false);
    assert_eq!(p_budget["reason"], "budget_spent");

    // Expired endpoint at as_of returns 404
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": expired,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 404);

    // 3. Personalized PageRank:
    // Weight knows higher than works_on -> b outranks c
    let (st, pr, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/pagerank",
        Some(&json!({
            "seeds": [a],
            "edge_types": ["knows", "works_on"],
            "edge_weights": {"knows": 3.0, "works_on": 1.0},
            "damping": 0.85,
            "max_iters": 200,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{pr}");
    assert_eq!(pr["converged"], true);
    let scores = pr["scores"].as_array().unwrap_or_else(|| panic!("scores"));
    let find_score = |id: &str| -> f64 {
        scores
            .iter()
            .find(|s| s["id"] == id)
            .and_then(|s| s["score"].as_f64())
            .unwrap_or(-1.0)
    };
    assert!(find_score(&b) > find_score(&c), "{pr}");
    assert!(
        find_score(&expired) < 0.0,
        "expired node must not appear in 2026 PageRank"
    );
    let total: f64 = scores.iter().filter_map(|s| s["score"].as_f64()).sum();
    assert!((total - 1.0).abs() < 1e-6, "total={total}");

    // Iteration cap 1 returns unconverged scores
    let (st, pr_iter1, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/pagerank",
        Some(&json!({
            "seeds": [a],
            "max_iters": 1,
            "tolerance": 1e-12,
            "limit": 2,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{pr_iter1}");
    assert_eq!(pr_iter1["iterations"], 1);
    assert_eq!(pr_iter1["converged"], false);
    assert_eq!(pr_iter1["scores"].as_array().map(Vec::len), Some(2));

    // TooManyNodes cap returns 400
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/pagerank",
        Some(&json!({
            "seeds": [a],
            "max_nodes": 2,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // Unknown or expired seed returns 404
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/pagerank",
        Some(&json!({
            "seeds": [expired],
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 404);

    // 4. Revision isolation: close `c` in rev2, verify current rejects c while rev1 still sees c!
    let (st, m2, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/mutate",
        Some(&json!({
            "operations": [
                {"op": "close_node", "id": c}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m2}");
    let rev2 = m2["revision"].as_i64().unwrap_or(0);
    assert!(rev2 > rev1);

    // At current revision, path a->d via knows (since works_on via c is closed)
    let (st, p_rev2, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_rev2}");
    assert_eq!(p_rev2["revision"], rev2);
    assert_eq!(p_rev2["path"]["nodes"], json!([a, b, d]));

    // At rev1, path a->d via c is still intact!
    let (st, p_rev1, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/paths",
        Some(&json!({
            "from": a,
            "to": d,
            "revision": rev1,
            "as_of": "2026-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{p_rev1}");
    assert_eq!(p_rev1["revision"], rev1);
    assert_eq!(p_rev1["path"]["nodes"], json!([a, c, d]));

    // Out-of-range revision returns 400
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/algo_g/traverse",
        Some(&json!({"seeds": [a], "revision": rev2 + 10})),
        None,
    )
    .await;
    assert_eq!(st, 400);

    // Invalid parameters return 400
    for (path, body) in [
        ("/v1/graphs/algo_g/traverse", json!({"seeds": []})),
        (
            "/v1/graphs/algo_g/traverse",
            json!({"seeds": [a], "direction": "sideways"}),
        ),
        (
            "/v1/graphs/algo_g/traverse",
            json!({"seeds": [a], "edge_weights": {"k": -1.0}}),
        ),
        (
            "/v1/graphs/algo_g/paths",
            json!({"from": a, "to": d, "max_hops": 999}),
        ),
        (
            "/v1/graphs/algo_g/pagerank",
            json!({"seeds": [a], "damping": 1.0}),
        ),
    ] {
        let (st, _, _) = req(port, "POST", path, Some(&body), None).await;
        assert_eq!(st, 400, "{path} {body}");
    }

    let _ = req(port, "DELETE", "/v1/graphs/algo_g", None, None).await;
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_scopes_control_traversal_paths_and_pagerank_per_graph() {
    let admin_tok = "adm-aaaa111111111111111111111111111111111111";
    let read_x_tok = "rdx-bbbb222222222222222222222222222222222222";
    let write_x_only = "wrx-cccc333333333333333333333333333333333333";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "reader_x", "kind": "service", "name": "Reader X"},
            {"id": "writer_x", "kind": "service", "name": "Writer X"}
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
                "id": "t-read-x",
                "user": "reader_x",
                "hash": token_hash(read_x_tok),
                "catalog": [],
                "grants": {"graph_x": ["read"]}
            },
            {
                "id": "t-write-x",
                "user": "writer_x",
                "hash": token_hash(write_x_only),
                "catalog": [],
                "grants": {"graph_x": ["write"]}
            }
        ]
    }))
    .await;
    let port = live.port();

    for name in ["graph_x", "graph_y"] {
        let (st, _, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "ontology": "none"})),
            Some(admin_tok),
        )
        .await;
        assert_eq!(st, 201);
    }

    let (st, m, _) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "ref_id": "n1", "type": "note"},
                {"op": "add_node", "ref_id": "n2", "type": "note"},
                {"op": "add_edge", "type": "links", "from": "n1", "to": "n2"}
            ]
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200);
    let n1 = m["results"][0]["id"].as_str().unwrap_or("");
    let n2 = m["results"][1]["id"].as_str().unwrap_or("");

    // Reader on graph_x succeeds on all 3 routes for graph_x
    for (suffix, body) in [
        ("traverse", json!({"seeds": [n1]})),
        ("paths", json!({"from": n1, "to": n2})),
        ("pagerank", json!({"seeds": [n1]})),
    ] {
        let (st, v, _) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_x/{suffix}"),
            Some(&body),
            Some(read_x_tok),
        )
        .await;
        assert_eq!(st, 200, "graph_x/{suffix}: {v}");

        // Same token gets 403 on graph_y
        let (st, _, _) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_y/{suffix}"),
            Some(&body),
            Some(read_x_tok),
        )
        .await;
        assert_eq!(st, 403, "graph_y/{suffix} must be forbidden");

        // Write-only token on graph_x gets 403 (requires Read scope)
        let (st, _, _) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_x/{suffix}"),
            Some(&body),
            Some(write_x_only),
        )
        .await;
        assert_eq!(st, 403, "write-only on graph_x/{suffix} must be forbidden");
    }

    for name in ["graph_x", "graph_y"] {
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
async fn graph_algo_routes_reject_never_store_inputs() {
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let (live, _dir) = start(json!({"never_store_patterns": ["top_secret_algo"]})).await;
    let port = live.port();

    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_algo_ns", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    for (suffix, body) in [
        ("traverse", json!({"seeds": [secret]})),
        (
            "traverse",
            json!({"seeds": ["n1"], "edge_types": ["top_secret_algo"]}),
        ),
        (
            "traverse",
            json!({"seeds": ["n1"], "edge_weights": {"top_secret_algo": 1.0}}),
        ),
        ("paths", json!({"from": secret, "to": "n2"})),
        (
            "paths",
            json!({"from": "n1", "to": "n2", "edge_types": ["top_secret_algo"]}),
        ),
        ("pagerank", json!({"seeds": ["top_secret_algo"]})),
    ] {
        let (st, resp, _) = req(
            port,
            "POST",
            &format!("/v1/graphs/g_algo_ns/{suffix}"),
            Some(&body),
            None,
        )
        .await;
        assert_eq!(st, 400, "{suffix} {body} should refuse never-store: {resp}");
    }

    live.stop().await;
}
