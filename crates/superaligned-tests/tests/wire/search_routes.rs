#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("search-routes-");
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
) -> (u16, Value) {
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
    (parsed.status, val)
}

fn hit_ids(v: &Value) -> Vec<String> {
    v["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits array: {v}"))
        .iter()
        .filter_map(|h| h["id"].as_str().map(str::to_owned))
        .collect()
}

fn node_ids(v: &Value) -> Vec<String> {
    v["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("nodes array: {v}"))
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn lexical_and_query_honor_visibility_revisions_and_caps() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_none", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    let (st, m1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "write",
                    "category": "fact",
                    "content": "Cobalt deployment runs on kubernetes cluster alpha",
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "Cobalt backup snapshot policy runs nightly",
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "p_ada",
                    "type": "person",
                    "properties": {"name": "Ada", "role": "cobalt architect", "age": 36, "geo": {"city": "London"}},
                    "valid_at": "2025-01-01T00:00:00Z",
                    "invalid_at": "2026-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "p_grace",
                    "type": "person",
                    "properties": {"name": "Grace", "role": "compiler lead", "age": 42, "geo": {"city": "New York"}},
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "p_gone",
                    "type": "person",
                    "properties": {"name": "Archived", "role": "cobalt archived", "status": "archived", "age": 99},
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "add_node",
                    "ref_id": "p_close",
                    "type": "person",
                    "properties": {"name": "Temp", "role": "cobalt temporary", "age": 25},
                    "valid_at": "2025-01-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m1}");
    let rev1 = m1["revision"].as_i64().unwrap_or(0);
    let mem_deploy_id = m1["results"][0]["id"].as_str().unwrap_or("").to_owned();
    let mem_backup_id = m1["results"][1]["id"].as_str().unwrap_or("").to_owned();
    let ada_id = m1["results"][2]["id"].as_str().unwrap_or("").to_owned();
    let grace_id = m1["results"][3]["id"].as_str().unwrap_or("").to_owned();
    let archived_id = m1["results"][4]["id"].as_str().unwrap_or("").to_owned();
    let close_id = m1["results"][5]["id"].as_str().unwrap_or("").to_owned();

    let (st, m2) = req(
        port,
        "POST",
        "/v1/graphs/g_none/apply",
        Some(&json!({
            "operations": [
                {"op": "retract", "target_id": mem_backup_id, "cause": "direct", "reason": "stale"},
                {"op": "close_node", "id": close_id},
                {
                    "op": "set_node",
                    "id": grace_id,
                    "type": "person",
                    "properties": {"name": "Grace", "role": "compiler lead", "age": 43, "geo": {"city": "Boston"}},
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

    let (st, lex_now) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/lexical",
        Some(&json!({"text": "cobalt", "limit": 10})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lex_now}");
    assert_eq!(lex_now["graph"], "g_none");
    assert_eq!(lex_now["revision"], rev2);
    assert_eq!(hit_ids(&lex_now), vec![mem_deploy_id.clone()]);
    assert_eq!(lex_now["hits"][0]["lexical_rank"], 1);

    let (st, lex_2025) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/lexical",
        Some(&json!({"text": "cobalt", "as_of": "2025-06-01T00:00:00Z", "limit": 10})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lex_2025}");
    let ids_2025 = hit_ids(&lex_2025);
    assert!(ids_2025.contains(&mem_deploy_id), "{lex_2025}");
    assert!(ids_2025.contains(&mem_backup_id), "{lex_2025}");
    assert!(ids_2025.contains(&ada_id), "{lex_2025}");
    assert!(!ids_2025.contains(&archived_id), "{lex_2025}");
    assert!(!ids_2025.contains(&close_id), "{lex_2025}");

    let (st, lex_rev1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/lexical",
        Some(&json!({"text": "cobalt", "revision": rev1, "as_of": "2025-06-01T00:00:00Z", "limit": 10})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lex_rev1}");
    assert_eq!(lex_rev1["revision"], rev1);
    let ids_rev1 = hit_ids(&lex_rev1);
    assert!(ids_rev1.contains(&close_id), "{lex_rev1}");
    assert!(!ids_rev1.contains(&archived_id), "{lex_rev1}");

    let (st, lex_capped) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/lexical",
        Some(&json!({"text": "cobalt", "as_of": "2025-06-01T00:00:00Z", "limit": 1})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lex_capped}");
    assert_eq!(hit_ids(&lex_capped).len(), 1);
    assert_eq!(lex_capped["has_more"], true);
    assert_eq!(lex_capped["next_offset"], 1);
    assert_eq!(lex_capped["hits"][0]["lexical_rank"], 1);

    let (st, lex_page2) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/lexical",
        Some(&json!({"text": "cobalt", "as_of": "2025-06-01T00:00:00Z", "limit": 2, "offset": 1})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{lex_page2}");
    assert_eq!(hit_ids(&lex_page2).len(), 2);
    assert_eq!(lex_page2["has_more"], false);
    assert!(lex_page2.get("next_offset").is_none());
    assert_eq!(lex_page2["hits"][0]["lexical_rank"], 2);
    assert_eq!(lex_page2["hits"][1]["lexical_rank"], 3);
    let mut paged_lex_ids = hit_ids(&lex_capped);
    paged_lex_ids.extend(hit_ids(&lex_page2));
    assert_eq!(paged_lex_ids, ids_2025);

    let (st, q_page1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "where": {"age": {"$ne": 99}},
            "order_by": "age",
            "order": "desc",
            "revision": rev1,
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 2,
            "offset": 0
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_page1}");
    assert_eq!(node_ids(&q_page1), vec![grace_id.clone(), ada_id.clone()]);
    assert_eq!(q_page1["has_more"], true);
    assert_eq!(q_page1["next_offset"], 2);

    let (st, q_page2) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "where": {"age": {"$ne": 99}},
            "order_by": "age",
            "order": "desc",
            "revision": rev1,
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 2,
            "offset": 2
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_page2}");
    assert_eq!(node_ids(&q_page2), vec![close_id.clone()]);
    assert_eq!(q_page2["has_more"], false);
    assert!(q_page2.get("next_offset").is_none());

    let (st, q_past) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "revision": rev1,
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 2,
            "offset": 99
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_past}");
    assert!(node_ids(&q_past).is_empty());
    assert_eq!(q_past["has_more"], false);
    assert!(q_past.get("next_offset").is_none());

    let (st, q_now) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "where": {"age": {"$gte": 30}, "geo.city": {"$prefix": "Bos"}},
            "order_by": "age",
            "order": "desc",
            "limit": 10
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_now}");
    assert_eq!(node_ids(&q_now), vec![grace_id.clone()]);
    assert_eq!(q_now["nodes"][0]["properties"]["age"], 43);

    let (st, q_rev1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "where": {"age": {"$ne": 99}},
            "order_by": "age",
            "order": "desc",
            "revision": rev1,
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 10
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_rev1}");
    assert_eq!(
        node_ids(&q_rev1),
        vec![grace_id.clone(), ada_id.clone(), close_id.clone()]
    );
    assert_eq!(q_rev1["nodes"][0]["properties"]["age"], 42);

    let (st, q_num) = req(
        port,
        "POST",
        "/v1/graphs/g_none/query",
        Some(&json!({
            "type": "person",
            "where": {"age": 36.0, "name": {"$in": ["Ada", "Grace"]}},
            "as_of": "2025-06-01T00:00:00Z"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{q_num}");
    assert_eq!(node_ids(&q_num), vec![ada_id]);

    for (target, body, want_status) in [
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "limit": 0}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "limit": 1001}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "offset": -1}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "offset": 1000001}),
            400,
        ),
        ("/v1/graphs/g_none/query", json!({"offset": -1}), 400),
        ("/v1/graphs/g_none/query", json!({"offset": 1000001}), 400),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "timeout_ms": 0}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "timeout_ms": 30001}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "as_of": "not-a-timestamp"}),
            400,
        ),
        (
            "/v1/graphs/g_none/search/lexical",
            json!({"text": "cobalt", "revision": -1}),
            400,
        ),
        (
            "/v1/graphs/g_none/query",
            json!({"where": {"age": {"$nope": 1}}}),
            400,
        ),
        ("/v1/graphs/g_none/query", json!({"order": "desc"}), 400),
    ] {
        let (st, resp) = req(port, "POST", target, Some(&body), None).await;
        assert_eq!(st, want_status, "{target} {body} -> {resp}");
    }

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_and_query_enforce_per_graph_read_scopes() {
    let admin_tok = "adm-1111111111111111111111111111111111111111";
    let x_read_tok = "xrd-2222222222222222222222222222222222222222";
    let x_write_tok = "xwr-3333333333333333333333333333333333333333";

    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "x_reader", "kind": "service", "name": "X Reader"},
            {"id": "x_writer", "kind": "service", "name": "X Writer"}
        ],
        "tokens": [
            {
                "id": "t-admin",
                "user": "admin",
                "hash": token_hash(admin_tok),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "erase"]}
            },
            {
                "id": "t-x-read",
                "user": "x_reader",
                "hash": token_hash(x_read_tok),
                "catalog": [],
                "grants": {"graph_x": ["read"]}
            },
            {
                "id": "t-x-write",
                "user": "x_writer",
                "hash": token_hash(x_write_tok),
                "catalog": [],
                "grants": {"graph_x": ["write"]}
            }
        ]
    }))
    .await;
    let port = live.port();

    for name in ["graph_x", "graph_y"] {
        let (st, v) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "ontology": "none"})),
            Some(admin_tok),
        )
        .await;
        assert_eq!(st, 201, "{name}: {v}");
    }

    let (st, mut_res) = req(
        port,
        "POST",
        "/v1/graphs/graph_x/apply",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"title": "scoped cobalt note"}}
            ]
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{mut_res}");
    let calls = [
        ("search/lexical", json!({"text": "cobalt", "limit": 5})),
        ("query", json!({"type": "note", "limit": 5})),
    ];

    for (suffix, body) in &calls {
        let (st, resp) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_x/{suffix}"),
            Some(body),
            Some(x_read_tok),
        )
        .await;
        assert_eq!(st, 200, "x_reader on graph_x/{suffix}: {resp}");

        let (st, resp) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_y/{suffix}"),
            Some(body),
            Some(x_read_tok),
        )
        .await;
        assert_eq!(st, 403, "x_reader on graph_y/{suffix}: {resp}");

        let (st, resp) = req(
            port,
            "POST",
            &format!("/v1/graphs/graph_x/{suffix}"),
            Some(body),
            Some(x_write_tok),
        )
        .await;
        assert_eq!(st, 403, "x_writer on graph_x/{suffix}: {resp}");
    }

    live.stop().await;
}
