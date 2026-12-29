#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

const ADA_TOK: &str = "ada-taskctx-111111111111111111111111111111";
const BOB_TOK: &str = "bob-taskctx-222222222222222222222222222222";

fn auth_extra() -> Value {
    json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada"},
            {"id": "bob", "kind": "user", "name": "Bob"}
        ],
        "tokens": [
            {
                "id": "ada-all",
                "user": "ada",
                "hash": token_hash(ADA_TOK),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]},
                "revoked": false
            },
            {
                "id": "bob-read",
                "user": "bob",
                "hash": token_hash(BOB_TOK),
                "catalog": [],
                "grants": {"*": ["read"]},
                "revoked": false
            }
        ]
    })
}

async fn start() -> (Booted, TempDir) {
    let dir = temp_dir("task-context-");
    let mut raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    for (k, v) in auth_extra().as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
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

async fn http_post(port: u16, token: &str, target: &str, body: Value) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let spec = json!({
        "method": "POST",
        "target": target,
        "headers": [
            ["Host", "{host}"],
            ["Content-Type", "application/json"],
            ["Authorization", format!("Bearer {token}")]
        ],
        "body": body.to_string(),
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let json = serde_json::from_str(&res.body).unwrap_or_else(|_| Value::String(res.body));
    (res.status, json)
}

async fn mcp_call(port: u16, token: &str, name: &str, args: Value) -> Value {
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": args},
    });
    let (status, body) = http_post(port, token, "/mcp", rpc).await;
    assert_eq!(status, 200, "{name} HTTP {status}: {body}");
    assert!(body.get("error").is_none(), "{name} failed: {body}");
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{name} missing text content: {body}"));
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

fn recall_ids(payload: &Value) -> Vec<String> {
    payload["includedMemories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect()
}

fn search_ids(payload: &Value) -> Vec<String> {
    payload["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["id"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn task_context_bridges_prompt_record_to_off_target_mcp_recall_and_search() {
    let (live, _dir) = start().await;
    let port = live.port();

    let (status, _) = http_post(port, ADA_TOK, "/v1/graphs", json!({"name": "alpha"})).await;
    assert_eq!(status, 201);

    let distractors = [
        "App configuration settings load from TOML files in etc/config.",
        "Runtime configuration settings support hot reload for logging.",
        "Theme configuration settings default to dark mode in desktop builds.",
        "Cache configuration settings expire entries after 60 seconds.",
        "Proxy configuration settings forward X-Forwarded-For headers.",
        "Telemetry configuration settings sample ten percent of traces.",
    ];
    let mut ops: Vec<Value> = distractors
        .iter()
        .map(|text| {
            json!({
                "op": "write",
                "content": text,
                "category": "fact",
                "workspace": "billing",
                "origin": "explicit",
                "status": "active"
            })
        })
        .collect();
    ops.push(json!({
        "op": "write",
        "ref_id": "target",
        "content": "The billing ledger migrates with sqlx-cli against schema billing_v2 on port 6432.",
        "category": "decision",
        "workspace": "billing",
        "origin": "explicit",
        "status": "active"
    }));
    let (status, applied) = http_post(
        port,
        ADA_TOK,
        "/v1/graphs/default/apply",
        json!({"operations": ops}),
    )
    .await;
    assert_eq!(status, 200, "{applied}");
    let target_id = applied["results"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|r| r["id"].as_str())
        .unwrap_or_else(|| panic!("missing target id: {applied}"))
        .to_owned();

    let off_query = "configuration settings";

    let bare_recall = mcp_call(
        port,
        ADA_TOK,
        "recall",
        json!({
            "prompt": off_query,
            "workspace": "billing",
            "withMemories": true,
            "limit": 5
        }),
    )
    .await;
    assert!(
        !recall_ids(&bare_recall).contains(&target_id),
        "expected bare recall to miss {target_id}, got {:?}",
        recall_ids(&bare_recall)
    );

    let bare_search = mcp_call(
        port,
        ADA_TOK,
        "search",
        json!({"query": off_query, "workspace": "billing", "limit": 5, "task_context": true}),
    )
    .await;
    assert!(
        !search_ids(&bare_search).contains(&target_id),
        "expected bare search to miss {target_id}, got {:?}",
        search_ids(&bare_search)
    );

    let (status, recorded) = http_post(
        port,
        ADA_TOK,
        "/v1/graphs/alpha/recalls",
        json!({
            "prompt": "How do we run billing_v2 ledger migrations with sqlx-cli on port 6432?",
            "sessionKey": "s1",
            "workspace": "billing",
            "taskContext": "record"
        }),
    )
    .await;
    assert_eq!(status, 200, "{recorded}");

    let ctx_recall = mcp_call(
        port,
        ADA_TOK,
        "recall",
        json!({
            "prompt": off_query,
            "workspace": "billing",
            "withMemories": true,
            "limit": 5
        }),
    )
    .await;
    let ctx_recall_ids = recall_ids(&ctx_recall);
    assert!(
        ctx_recall_ids.len() <= 5 && ctx_recall_ids.contains(&target_id),
        "expected MCP recall with task context to find {target_id} in top 5, got {ctx_recall_ids:?}"
    );

    let ctx_search = mcp_call(
        port,
        ADA_TOK,
        "search",
        json!({"query": off_query, "workspace": "billing", "limit": 5, "task_context": true}),
    )
    .await;
    let ctx_search_ids = search_ids(&ctx_search);
    assert!(
        ctx_search_ids.len() <= 5 && ctx_search_ids.contains(&target_id),
        "expected MCP search with task context to find {target_id} in top 5, got {ctx_search_ids:?}"
    );

    let opt_out_recall = mcp_call(
        port,
        ADA_TOK,
        "recall",
        json!({
            "prompt": off_query,
            "workspace": "billing",
            "withMemories": true,
            "limit": 5,
            "taskContext": "off"
        }),
    )
    .await;
    assert!(
        !recall_ids(&opt_out_recall).contains(&target_id),
        "expected opt-out recall to miss {target_id}, got {:?}",
        recall_ids(&opt_out_recall)
    );

    let opt_out_search = mcp_call(
        port,
        ADA_TOK,
        "search",
        json!({
            "query": off_query,
            "workspace": "billing",
            "limit": 5
        }),
    )
    .await;
    assert!(
        !search_ids(&opt_out_search).contains(&target_id),
        "expected opt-out search to miss {target_id}, got {:?}",
        search_ids(&opt_out_search)
    );

    let (status, raw_http_recall) = http_post(
        port,
        ADA_TOK,
        "/v1/graphs/default/recalls",
        json!({
            "prompt": off_query,
            "workspace": "billing",
            "limit": 5
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!recall_ids(&raw_http_recall).contains(&target_id));

    let (status, raw_http_search) = http_post(
        port,
        ADA_TOK,
        "/v1/graphs/default/search/lexical",
        json!({
            "text": off_query,
            "limit": 5
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!search_ids(&raw_http_search).contains(&target_id));

    let bob_recall = mcp_call(
        port,
        BOB_TOK,
        "recall",
        json!({
            "prompt": off_query,
            "workspace": "billing",
            "withMemories": true,
            "limit": 5
        }),
    )
    .await;
    assert!(
        !recall_ids(&bob_recall).contains(&target_id),
        "expected actor isolation for bob recall, got {:?}",
        recall_ids(&bob_recall)
    );

    let bob_search = mcp_call(
        port,
        BOB_TOK,
        "search",
        json!({"query": off_query, "workspace": "billing", "limit": 5, "task_context": true}),
    )
    .await;
    assert!(
        !search_ids(&bob_search).contains(&target_id),
        "expected actor isolation for bob search, got {:?}",
        search_ids(&bob_search)
    );

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_from_another_session_or_workspace_does_not_change_recall_or_search() {
    let (live, _dir) = start().await;
    let port = live.port();
    let ops: Vec<Value> = [
        "We use pnpm here, not npm.",
        "Please don't force push again.",
        "The api runs on port 4000.",
    ]
    .iter()
    .map(|text| {
        json!({
            "op": "write",
            "content": text,
            "category": "fact",
            "origin": "explicit",
            "status": "active"
        })
    })
    .collect();
    let (status, applied) = http_post(
        port,
        ADA_TOK,
        "/v1/graphs/default/apply",
        json!({"operations": ops}),
    )
    .await;
    assert_eq!(status, 200, "{applied}");
    let ids: Vec<String> = applied["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let record = async |session: &str, workspace: &str, prompt: &str| {
        let (status, body) = http_post(
            port,
            ADA_TOK,
            "/v1/graphs/default/recalls",
            json!({
                "prompt": prompt,
                "sessionKey": session,
                "workspace": workspace,
                "taskContext": "record"
            }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
    };
    let question = "should I use npm or pnpm?";
    let off_topic =
        "rewrite the billing email template with a friendlier tone and shorter paragraphs";

    record("other", "elsewhere", off_topic).await;
    record("other-2", "elsewhere", "can I force push the branch?").await;
    for scope in [
        json!({}),
        json!({"workspace": "shop"}),
        json!({"workspace": "elsewhere"}),
        json!({"sessionKey": "mine", "workspace": "elsewhere"}),
    ] {
        let mut args = json!({"prompt": question, "withMemories": true});
        for (k, v) in scope.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        let found = mcp_call(port, ADA_TOK, "recall", args).await;
        assert_eq!(recall_ids(&found), ids[..1], "{scope}");
    }
    let searched = mcp_call(port, ADA_TOK, "search", json!({"query": "pnpm"})).await;
    assert_eq!(search_ids(&searched), ids[..1]);

    record("mine", "shop", "force push again").await;
    let found = mcp_call(
        port,
        ADA_TOK,
        "search",
        json!({"query": "pnpm", "session_key": "mine", "task_context": true}),
    )
    .await;
    assert_eq!(search_ids(&found), ids[..2]);

    live.stop().await;
}
