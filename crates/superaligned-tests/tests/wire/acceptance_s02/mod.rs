#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::store::postgres::Graphs;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::temp_dir;

const ADMIN_TOK: &str = "adm-s02-11111111111111111111111111111111";
const ALPHA_TOK: &str = "alp-s02-22222222222222222222222222222222";
const BETA_TOK: &str = "bet-s02-33333333333333333333333333333333";

fn token_auth_config(db_url: &str) -> Value {
    json!({
        "database_url": db_url,
        "listen_address": "127.0.0.1",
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
                "grants": {"alpha": ["read", "write", "lifecycle", "erase"]}
            },
            {
                "id": "t-beta",
                "user": "svc_beta",
                "hash": token_hash(BETA_TOK),
                "catalog": [],
                "grants": {"beta": ["read", "write", "lifecycle", "erase"]}
            }
        ]
    })
}

async fn boot_server(db_url: &str) -> Booted {
    let raw = token_auth_config(db_url);
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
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

fn included_ids(v: &Value) -> Vec<String> {
    v["includedMemories"]
        .as_array()
        .unwrap_or_else(|| panic!("expected includedMemories array: {v}"))
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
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
async fn plain_pg18_baseline_write_recall_correct_erase_restart_and_graph_isolation() {
    let dir = temp_dir("acceptance-s02-");
    let db_url = dir.database_url();

    let live1 = boot_server(&db_url).await;
    let base_url = superaligned_engine::store::testing::database_url();
    let (pg, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("postgres connect failed: {e}"));
    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });
    let vector_available: bool = pg
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'vector')",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("pg_available_extensions query failed: {e}"))
        .get(0);
    let exts = pg
        .query("SELECT extname FROM pg_extension", &[])
        .await
        .unwrap_or_else(|e| panic!("pg_extension query failed: {e}"));
    let ext_names: Vec<String> = exts.iter().map(|r| r.get::<_, String>(0)).collect();
    assert_eq!(
        ext_names.iter().any(|e| e == "vector"),
        vector_available,
        "vector extension state must match availability: available={vector_available} installed={ext_names:?}"
    );
    drop(pg);
    conn_task.abort();

    let port1 = live1.port();
    for graph in ["alpha", "beta"] {
        let (st, v) = req(
            port1,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": graph, "ontology": "none"})),
            Some(ADMIN_TOK),
        )
        .await;
        assert_eq!(st, 201, "create {graph}: {v}");
    }

    let mut ops: Vec<Value> = (0..28)
        .map(|i| {
            json!({
                "op": "write",
                "category": "fact",
                "content": format!("background log entry alpha topic_{i} section_{}", i % 5)
            })
        })
        .collect();
    let cluster_start = ops.len();
    for i in 0..4 {
        ops.push(json!({
            "op": "write",
            "category": "fact",
            "content": format!("cobalt_limit_cluster node_{i} keeps replica shard_{i}")
        }));
    }
    let strong_idx = ops.len();
    ops.push(json!({
        "op": "write",
        "category": "fact",
        "content": "quartz falcon zephyr cobalt nebula prism velvet mango obsidian"
    }));
    let old_fact_idx = ops.len();
    ops.push(json!({
        "op": "write",
        "category": "fact",
        "content": "alpha primary datastore is sqlite"
    }));
    let erase_idx = ops.len();
    ops.push(json!({
        "op": "write",
        "category": "fact",
        "content": "phantom_erased_9412 secret token"
    }));
    ops.push(json!({
        "op": "write",
        "category": "fact",
        "content": "alpha_only_marker shared_cross_canary_token"
    }));

    let (st, seeded) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/apply",
        Some(&json!({"operations": ops})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "seed alpha: {seeded}");
    let results = seeded["results"]
        .as_array()
        .unwrap_or_else(|| panic!("missing results: {seeded}"));
    let strong_id = results[strong_idx]["id"].as_str().unwrap_or("").to_owned();
    let old_fact_id = results[old_fact_idx]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let erase_id = results[erase_idx]["id"].as_str().unwrap_or("").to_owned();
    assert!(!strong_id.is_empty());
    assert!(!old_fact_id.is_empty());
    assert!(!erase_id.is_empty());
    assert!(results.len() > cluster_start + 4);

    let (st, got_node) = req(
        port1,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{strong_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{got_node}");
    assert!(got_node.to_string().contains("quartz falcon zephyr"));

    let (st, lex) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "quartz falcon zephyr", "limit": 5})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{lex}");
    assert!(hit_ids(&lex).contains(&strong_id), "{lex}");

    let (st, rec_all) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "cobalt_limit_cluster replica shard", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_all}");
    assert!(
        included_ids(&rec_all).len() >= 4,
        "expected >= 4 cluster hits without limit: {rec_all}"
    );

    let (st, rec_lim) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "cobalt_limit_cluster replica shard", "limit": 2, "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_lim}");
    assert_eq!(
        included_ids(&rec_lim).len(),
        2,
        "limit=2 must cap includedMemories: {rec_lim}"
    );

    let (st, rec_empty) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "unrelated acknowledgement okay thanks", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_empty}");
    assert_eq!(rec_empty["context"], "");
    assert!(included_ids(&rec_empty).is_empty(), "{rec_empty}");

    let (st, rec_hit) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({
            "prompt": "quartz falcon zephyr cobalt nebula prism velvet mango obsidian",
            "withMemories": true
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_hit}");
    assert!(
        !rec_hit["context"].as_str().unwrap_or_default().is_empty(),
        "{rec_hit}"
    );
    assert!(included_ids(&rec_hit).contains(&strong_id), "{rec_hit}");

    let (st, corrected) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "retract",
                    "target_id": old_fact_id,
                    "cause": "correction",
                    "reason": "migrated datastore"
                },
                {
                    "op": "write",
                    "category": "fact",
                    "content": "alpha primary datastore is postgres 18",
                    "links": [{"kind": "corrects", "targetId": old_fact_id}]
                }
            ]
        })),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{corrected}");
    let new_fact_id = corrected["results"][1]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert!(!new_fact_id.is_empty());

    let (st, rec_corr) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "alpha primary datastore", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_corr}");
    let corr_ids = included_ids(&rec_corr);
    assert!(corr_ids.contains(&new_fact_id), "{rec_corr}");
    assert!(!corr_ids.contains(&old_fact_id), "{rec_corr}");
    assert!(
        rec_corr["context"]
            .as_str()
            .is_some_and(|c| c.contains("postgres 18") && !c.contains("sqlite")),
        "{rec_corr}"
    );

    let (st, erased) = req(
        port1,
        "DELETE",
        &format!("/v1/graphs/alpha/nodes/{erase_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{erased}");
    assert_eq!(erased["erased"], true);

    for path in [
        format!("/v1/graphs/alpha/nodes/{erase_id}"),
        format!("/v1/graphs/alpha/nodes/{erase_id}?revision=1"),
    ] {
        let (st, _) = req(port1, "GET", &path, None, Some(ALPHA_TOK)).await;
        assert_eq!(st, 404, "erased node must return 404 at {path}");
    }

    let (st, lex_erased) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/search/lexical",
        Some(&json!({"text": "phantom_erased_9412", "limit": 10})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{lex_erased}");
    assert!(hit_ids(&lex_erased).is_empty(), "{lex_erased}");

    let (st, rec_erased) = req(
        port1,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "phantom_erased_9412", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{rec_erased}");
    assert!(!included_ids(&rec_erased).contains(&erase_id));
    assert!(!rec_erased.to_string().contains("phantom_erased_9412"));

    let alpha_store = Graphs::new(dir.store().clone())
        .open_graph("alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("alpha graph store missing"));
    let tomb = alpha_store
        .storage()
        .tombstone(&erase_id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(tomb.is_some(), "tombstone must exist for {erase_id}");

    let (st, seeded_beta) = req(
        port1,
        "POST",
        "/v1/graphs/beta/apply",
        Some(&json!({
            "operations": [
                {"op": "write", "category": "fact", "content": "beta_only_marker shared_cross_canary_token"},
                {"op": "write", "category": "fact", "content": "beta isolated canary_delta_77"}
            ]
        })),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{seeded_beta}");

    live1.stop().await;
    let live2 = boot_server(&db_url).await;
    let port2 = live2.port();

    let (st, after_restart) = req(
        port2,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "alpha primary datastore", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{after_restart}");
    let restart_ids = included_ids(&after_restart);
    assert!(restart_ids.contains(&new_fact_id), "{after_restart}");
    assert!(!restart_ids.contains(&old_fact_id), "{after_restart}");

    let (st, _) = req(
        port2,
        "GET",
        &format!("/v1/graphs/alpha/nodes/{erase_id}"),
        None,
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 404);

    let (st, alpha_iso) = req(
        port2,
        "POST",
        "/v1/graphs/alpha/recalls",
        Some(&json!({"prompt": "shared_cross_canary_token canary_delta_77", "withMemories": true})),
        Some(ALPHA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{alpha_iso}");
    let alpha_text = alpha_iso.to_string();
    assert!(alpha_text.contains("alpha_only_marker"), "{alpha_iso}");
    assert!(!alpha_text.contains("beta_only_marker"), "{alpha_iso}");
    assert!(!alpha_text.contains("canary_delta_77"), "{alpha_iso}");

    let (st, beta_iso) = req(
        port2,
        "POST",
        "/v1/graphs/beta/recalls",
        Some(&json!({"prompt": "shared_cross_canary_token quartz falcon", "withMemories": true})),
        Some(BETA_TOK),
    )
    .await;
    assert_eq!(st, 200, "{beta_iso}");
    let beta_text = beta_iso.to_string();
    assert!(beta_text.contains("beta_only_marker"), "{beta_iso}");
    assert!(!beta_text.contains("alpha_only_marker"), "{beta_iso}");
    assert!(!beta_text.contains("quartz falcon"), "{beta_iso}");

    let (st, default_iso) = req(
        port2,
        "POST",
        "/v1/recalls",
        Some(&json!({"prompt": "shared_cross_canary_token", "withMemories": true})),
        Some(ADMIN_TOK),
    )
    .await;
    assert_eq!(st, 200, "{default_iso}");
    let default_text = default_iso.to_string();
    assert!(!default_text.contains("alpha_only_marker"), "{default_iso}");
    assert!(!default_text.contains("beta_only_marker"), "{default_iso}");

    for (path, tok) in [
        ("/v1/graphs/beta/recalls", ALPHA_TOK),
        ("/v1/recalls", ALPHA_TOK),
        ("/v1/graphs/alpha/recalls", BETA_TOK),
        ("/v1/recalls", BETA_TOK),
    ] {
        let (st, denied) = req(
            port2,
            "POST",
            path,
            Some(&json!({"prompt": "shared_cross_canary_token"})),
            Some(tok),
        )
        .await;
        assert_eq!(st, 403, "expected 403 on {path}: {denied}");
    }

    live2.stop().await;
}
