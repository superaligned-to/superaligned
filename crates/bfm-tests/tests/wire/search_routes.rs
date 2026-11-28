#![recursion_limit = "256"]

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::time::Duration;

use bfm_engine::core::access::token_hash;
use bfm_engine::core::compat::Env;
use bfm_engine::server::boot::{BootOpts, Booted, boot};
use bfm_engine::service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("search-routes-");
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
            env: Some(Env::new()),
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
async fn lexical_vector_hybrid_and_query_with_embedding_driver_none() {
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

    // 1. Seed a mix of memory records (with content) and entity/graph nodes (with properties)
    let (st, m1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/mutate",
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

    // Attach caller-supplied vectors in space "s3"
    for (id, vec3) in [
        (&mem_deploy_id, [1.0, 0.0, 0.0]),
        (&mem_backup_id, [0.8, 0.6, 0.0]),
        (&ada_id, [0.9, 0.1, 0.0]),
        (&grace_id, [0.0, 1.0, 0.0]),
        (&archived_id, [1.0, 0.0, 0.0]),
        (&close_id, [0.99, 0.01, 0.0]),
    ] {
        let (st, pv) = req(
            port,
            "PUT",
            &format!("/v1/graphs/g_none/nodes/{id}/vectors"),
            Some(&json!({
                "space": {"id": "s3", "model": "custom", "dimensions": 3},
                "vector": vec3
            })),
            None,
        )
        .await;
        assert_eq!(st, 200, "{pv}");
    }

    // Revision 2: retract mem_backup_id, close close_id, and update grace's age
    let (st, m2) = req(
        port,
        "POST",
        "/v1/graphs/g_none/mutate",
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

    // 2. With embedding_driver = "none", text-only vector search and text-only hybrid search return clear 400 error
    let (st, err_vec) = req(
        port,
        "POST",
        "/v1/graphs/g_none/vectors/search",
        Some(&json!({"text": "cobalt"})),
        None,
    )
    .await;
    assert_eq!(st, 400, "{err_vec}");
    assert!(
        err_vec["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("embedding_driver") && m.contains("none")),
        "{err_vec}"
    );

    let (st, err_hyb) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/hybrid",
        Some(&json!({"text": "cobalt"})),
        None,
    )
    .await;
    assert_eq!(st, 400, "{err_hyb}");
    assert!(
        err_hyb["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("embedding_driver") && m.contains("none")),
        "{err_hyb}"
    );

    // 3. Lexical search works at current time: finds active mem_deploy_id; hides retracted, archived, closed, and expired ada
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
    assert_eq!(lex_now["degraded"], false);
    assert_eq!(hit_ids(&lex_now), vec![mem_deploy_id.clone()]);
    assert_eq!(lex_now["hits"][0]["lexical_rank"], 1);

    // Lexical search as_of 2025-06-01 restores valid-window ada & pre-retraction backup, never restores archived or closed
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

    // Lexical search at rev1 + as_of 2025-06-01 also sees close_id before close_node, still never archived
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

    // Result cap applies to lexical search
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

    // 4. Vector search with supplied embedding works with embedding_driver = "none" and honors visibility + as_of + revision
    let (st, vec_now) = req(
        port,
        "POST",
        "/v1/graphs/g_none/vectors/search",
        Some(&json!({"space": "s3", "vector": [1.0, 0.0, 0.0], "limit": 10})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vec_now}");
    assert_eq!(vec_now["space"], "s3");
    assert_eq!(
        hit_ids(&vec_now),
        vec![mem_deploy_id.clone(), grace_id.clone()]
    );

    let (st, vec_rev1) = req(
        port,
        "POST",
        "/v1/graphs/g_none/vectors/search",
        Some(&json!({
            "space": "s3",
            "vector": [1.0, 0.0, 0.0],
            "revision": rev1,
            "as_of": "2025-06-01T00:00:00Z",
            "limit": 3
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vec_rev1}");
    let v_rev1_ids = hit_ids(&vec_rev1);
    assert_eq!(v_rev1_ids.len(), 3);
    assert!(!v_rev1_ids.contains(&archived_id));
    assert!(v_rev1_ids.contains(&close_id));

    // 5. Hybrid search with supplied embedding fuses lexical and vector rankings
    let (st, hyb) = req(
        port,
        "POST",
        "/v1/graphs/g_none/search/hybrid",
        Some(&json!({
            "text": "kubernetes",
            "space": "s3",
            "vector": [0.0, 1.0, 0.0],
            "weights": {"lexical": 1.0, "vector": 1.0},
            "limit": 10
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{hyb}");
    assert_eq!(hyb["space"], "s3");
    assert_eq!(hyb["degraded"], false);
    let h_ids = hit_ids(&hyb);
    assert!(h_ids.contains(&mem_deploy_id), "{hyb}");
    assert!(h_ids.contains(&grace_id), "{hyb}");

    // 6. Structured query by type, where operators, order_by, as_of, revision, and limit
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

    // Query at rev1 + as_of 2025-06-01 sees old age (42), New York, Ada (36), and close_id (25) ordered desc; never archived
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

    // Numeric float/int equality and $in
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

    // 7. Validation checks for caps and malformed inputs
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
            "/v1/graphs/g_none/vectors/search",
            json!({"text": "cobalt", "space": "s3", "vector": [1.0, 0.0, 0.0]}),
            400,
        ),
        (
            "/v1/graphs/g_none/vectors/search",
            json!({"space": "missing_space", "vector": [1.0, 0.0, 0.0]}),
            404,
        ),
        (
            "/v1/graphs/g_none/search/hybrid",
            json!({"text": "cobalt", "space": "s3", "vector": [1.0, 0.0, 0.0], "weights": {"bogus": 1.0}}),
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
async fn vector_and_hybrid_by_text_with_mock_provider_and_timeout_caps() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let provider_port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .port();
    let mode_status = Arc::new(AtomicU16::new(200));
    let delay_ms = Arc::new(AtomicU64::new(0));
    let provider = {
        let mode_status = Arc::clone(&mode_status);
        let delay_ms = Arc::clone(&delay_ms);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mode_status = Arc::clone(&mode_status);
                let delay_ms = Arc::clone(&delay_ms);
                tokio::spawn(async move {
                    let body = read_http_body(&mut sock).await;
                    let delay = delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let st = mode_status.load(Ordering::SeqCst);
                    let (status_line, resp_body) = if st != 200 {
                        (
                            "HTTP/1.1 503 Service Unavailable",
                            json!({"error": {"message": "provider unavailable"}}).to_string(),
                        )
                    } else {
                        let req_val: Value =
                            serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let count = req_val["input"].as_array().map_or(1, Vec::len);
                        let data: Vec<Value> = (0..count)
                            .map(|i| json!({"index": i, "embedding": [1.0, 0.0, 0.0]}))
                            .collect();
                        (
                            "HTTP/1.1 200 OK",
                            json!({"data": data, "usage": {"prompt_tokens": 1, "total_tokens": 1}})
                                .to_string(),
                        )
                    };
                    let http = format!(
                        "{status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(http.as_bytes()).await;
                });
            }
        })
    };

    // Deliberately omit embedding_dimensions to test observed space resolution on first embed
    let (live, dir) = start(json!({
        "embedding_driver": "openai-compatible",
        "embedding_base_url": format!("http://127.0.0.1:{provider_port}/v1"),
        "embedding_api_key": "test-only",
        "embedding_model": "m-embed",
        "embedding_timeout_ms": 5000
    }))
    .await;
    let port = live.port();

    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_embed", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    let (st, mutated) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "write",
                    "category": "fact",
                    "content": "cobalt deployment handbook on staging",
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "unrelated cafeteria lunch menu",
                    "valid_at": "2025-01-01T00:00:00Z"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "retracted cobalt deployment draft",
                    "valid_at": "2025-01-01T00:00:00Z"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{mutated}");
    let id1 = mutated["results"][0]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let id2 = mutated["results"][1]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let id3 = mutated["results"][2]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    // Retract id3
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/mutate",
        Some(&json!({
            "operations": [{"op": "retract", "target_id": id3, "cause": "direct"}]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);

    // Search before any vectors exist in m-embed@3: text vector returns empty 200; hybrid returns lexical hit
    let (st, vec_empty) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/vectors/search",
        Some(&json!({"text": "cobalt deployment", "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vec_empty}");
    assert_eq!(vec_empty["space"], "m-embed@3");
    assert!(hit_ids(&vec_empty).is_empty());

    // Client PUT into the configured embedding space is rejected with 409; server/worker vectors
    // for m-embed@3 are written via VectorStore with content hashes.
    let (st, pv) = req(
        port,
        "PUT",
        &format!("/v1/graphs/g_embed/nodes/{id1}/vectors"),
        Some(&json!({
            "space": {"id": "m-embed@3", "model": "m-embed", "dimensions": 3},
            "vector": [0.9, 0.1, 0.0]
        })),
        None,
    )
    .await;
    assert_eq!(st, 409, "configured embedding space must reject PUT: {pv}");

    let emb_space = bfm_engine::service::embeddings::make_space("m-embed", 3.0, None)
        .unwrap_or_else(|e| panic!("{e}"));
    let graph_vectors = bfm_engine::service::embeddings::vector_store::vector_store_for(
        &dir.path().join("graphs").join("g_embed"),
        bfm_engine::store::vectors::Owner::Node,
        &emb_space,
    );
    graph_vectors
        .upsert(&[
            (
                id1.clone(),
                "cobalt deployment handbook on staging".to_owned(),
                vec![0.9, 0.1, 0.0],
            ),
            (
                id2.clone(),
                "unrelated cafeteria lunch menu".to_owned(),
                vec![0.8, 0.2, 0.0],
            ),
            (
                id3.clone(),
                "retracted cobalt deployment draft".to_owned(),
                vec![1.0, 0.0, 0.0],
            ),
        ])
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));

    // Vector search by text returns visible nodes only (id3 retracted!)
    let (st, vec_res) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/vectors/search",
        Some(&json!({"text": "cobalt deployment", "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{vec_res}");
    assert_eq!(vec_res["space"], "m-embed@3");
    assert_eq!(hit_ids(&vec_res), vec![id1.clone(), id2.clone()]);

    // Hybrid search by text merges BM25 and vector
    let (st, hyb_res) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/search/hybrid",
        Some(&json!({"text": "cobalt deployment", "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{hyb_res}");
    assert_eq!(hyb_res["space"], "m-embed@3");
    assert_eq!(hyb_res["degraded"], false);
    assert_eq!(hyb_res["hits"][0]["id"], id1);
    assert_eq!(hyb_res["hits"][0]["lexical_rank"], 1);
    assert_eq!(hyb_res["hits"][0]["vector_rank"], 1);

    // Provider 503 outage: vector search fails 503, hybrid degrades to lexical with 200 + degraded=true
    mode_status.store(503, Ordering::SeqCst);
    let (st, vec_down) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/vectors/search",
        Some(&json!({"text": "cobalt outage check", "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 503, "{vec_down}");

    let (st, hyb_down) = req(
        port,
        "POST",
        "/v1/graphs/g_embed/search/hybrid",
        Some(&json!({"text": "cobalt outage check", "limit": 5})),
        None,
    )
    .await;
    assert_eq!(st, 200, "{hyb_down}");
    assert_eq!(hyb_down["degraded"], true);
    assert!(hyb_down["degraded_reason"].is_string(), "{hyb_down}");
    assert_eq!(hit_ids(&hyb_down), vec![id1.clone()]);

    // Provider timeout: time cap bounds both vectors/search and search/hybrid promptly with 504
    mode_status.store(200, Ordering::SeqCst);
    delay_ms.store(500, Ordering::SeqCst);
    for (target, query_text) in [
        ("/v1/graphs/g_embed/vectors/search", "slow vector cap probe"),
        ("/v1/graphs/g_embed/search/hybrid", "slow hybrid cap probe"),
    ] {
        let (st, timed_out) = tokio::time::timeout(
            Duration::from_millis(300),
            req(
                port,
                "POST",
                target,
                Some(&json!({"text": query_text, "timeout_ms": 40})),
                None,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{target} ignored timeout_ms"));
        assert_eq!(st, 504, "{target}: {timed_out}");
        assert_eq!(timed_out["error"]["code"], "unavailable");
    }

    live.stop().await;
    provider.abort();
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
        "/v1/graphs/graph_x/mutate",
        Some(&json!({
            "operations": [
                {"op": "add_node", "type": "note", "properties": {"title": "scoped cobalt note"}}
            ]
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200, "{mut_res}");
    let node_id = mut_res["results"][0]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    let (st, _) = req(
        port,
        "PUT",
        &format!("/v1/graphs/graph_x/nodes/{node_id}/vectors"),
        Some(&json!({
            "space": {"id": "s2", "dimensions": 2},
            "vector": [1.0, 0.0]
        })),
        Some(admin_tok),
    )
    .await;
    assert_eq!(st, 200);

    let calls = [
        (
            "vectors/search",
            json!({"space": "s2", "vector": [1.0, 0.0], "limit": 5}),
        ),
        ("search/lexical", json!({"text": "cobalt", "limit": 5})),
        (
            "search/hybrid",
            json!({"text": "cobalt", "space": "s2", "vector": [1.0, 0.0], "limit": 5}),
        ),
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

#[tokio::test(flavor = "multi_thread")]
async fn search_routes_reject_never_store_queries() {
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let (live, _dir) = start(json!({"never_store_patterns": ["top_secret_query"]})).await;
    let port = live.port();

    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_ns", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    for (suffix, body) in [
        ("search/lexical", json!({"text": secret, "limit": 5})),
        (
            "search/lexical",
            json!({"text": "top_secret_query", "limit": 5}),
        ),
        (
            "search/hybrid",
            json!({"text": secret, "space": "s1", "vector": [1.0, 0.0], "limit": 5}),
        ),
        (
            "search/hybrid",
            json!({"text": "ok", "space": "top_secret_query", "vector": [1.0, 0.0], "limit": 5}),
        ),
        (
            "vectors/search",
            json!({"space": "top_secret_query", "vector": [1.0, 0.0], "limit": 5}),
        ),
        (
            "query",
            json!({"where": {"secret_field": secret}, "limit": 5}),
        ),
        ("query", json!({"type": "top_secret_query", "limit": 5})),
        ("query", json!({"order_by": "top_secret_query", "limit": 5})),
    ] {
        let (st, resp) = req(
            port,
            "POST",
            &format!("/v1/graphs/g_ns/{suffix}"),
            Some(&body),
            None,
        )
        .await;
        assert_eq!(st, 400, "{suffix} {body} should refuse never-store: {resp}");
    }

    live.stop().await;
}
