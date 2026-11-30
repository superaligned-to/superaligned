#![recursion_limit = "256"]

use bfm_engine::core::compat::Env;
use bfm_engine::server::boot::{BootOpts, boot, runtime};
use bfm_engine::service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::Value;
use serde_json::json;

async fn call(port: u16, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    call_with_headers(port, method, target, json!([["Host", "{host}"]]), body).await
}

async fn call_with_headers(
    port: u16,
    method: &str,
    target: &str,
    headers: Value,
    body: Option<Value>,
) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({"method": method, "target": target, "headers": headers});
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    let raw = exchange(port, wire(&spec, &host)).await;
    let res = parse(&raw, &host);
    let body = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    (res.status, body)
}

async fn tool(port: u16, name: &str, args: Value) -> Value {
    let rpc = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let (st, b) = call(port, "POST", "/mcp", Some(rpc)).await;
    assert_eq!(st, 200, "{b}");
    b
}

fn text_of(b: &Value) -> Value {
    let text = b["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{b}"));
    serde_json::from_str(text).unwrap_or(Value::Null)
}

#[test]
fn recall_takes_abstain_and_refuses_harness_vocabulary() {
    let rt = runtime().unwrap_or_else(|error| panic!("{error}"));
    rt.block_on(async {
        let dir = temp_dir("memory-boot-abstain-");
        let raw = serde_json::from_str::<Value>(
            &json!({
                "data_dir": dir.path().to_string_lossy(),
                "database_url": dir.database_url(),
                "listen_address": "127.0.0.1",
            })
            .to_string(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let cfg = parse_config(&raw, &Env::new(), "/home/test")
            .unwrap_or_else(|error| panic!("{error:?}"));
        let live = boot(
            cfg,
            BootOpts {
                port: Some(0),
                env: Some(Env::new()),
                ..BootOpts::default()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let port = live.port();
        let ok = text_of(&tool(port, "recall_run", json!({"prompt": "x", "abstain": true})).await);
        assert!(ok["context"].is_string(), "{ok}");
        let bad = tool(
            port,
            "recall_run",
            json!({"prompt": "x", "harnessEvent": "context.resolve"}),
        )
        .await;
        assert!(
            bad["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("unknown argument")),
            "{bad}"
        );
        live.stop().await;
    });
}

#[test]
fn local_capture_and_memory_share_one_pool_without_login() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|error| panic!("{error}"));
    rt.block_on(async {
        let dir = temp_dir("memory-personal-projects-");
        let raw = serde_json::from_str::<Value>(
            &json!({
                "data_dir": dir.path().to_string_lossy(),
                "database_url": dir.database_url(),
                "embedding_driver": "none",
                "listen_address": "127.0.0.1",
            })
            .to_string(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let cfg = parse_config(&raw, &Env::new(), "/home/test")
            .unwrap_or_else(|error| panic!("{error:?}"));
        let live = boot(
            cfg,
            BootOpts {
                port: Some(0),
                env: Some(Env::new()),
                ..BootOpts::default()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let port = live.port();
        let (status, health) = call(port, "GET", "/v1/health", None).await;
        assert_eq!(status, 200, "{health}");
        assert_eq!(health["ok"], true);
        assert_eq!(health["database"]["ok"], true, "{health}");
        assert_eq!(
            health["database"]["schemaVersion"], health["database"]["currentSchemaVersion"],
            "{health}"
        );
        let (status, ready) = call(port, "GET", "/readyz", None).await;
        assert_eq!(status, 200, "{ready}");
        assert_eq!(ready, json!({"ok": true}));

        let written = text_of(
            &tool(
                port,
                "graph_mutate",
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "write",
                        "content": "The beta renderer uses an amber deployment marker.",
                        "category": "fact"
                    }]
                }),
            )
            .await,
        );
        let id = written["results"][0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{written}"));
        let (status, memory) = call(
            port,
            "GET",
            &format!("/v1/graphs/default/nodes/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{memory}");
        assert_eq!(
            memory["content"],
            "The beta renderer uses an amber deployment marker."
        );
        let (status, refused) = call(
            port,
            "GET",
            &format!("/v1/graphs/default/nodes/{id}?namespace=default"),
            None,
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(refused["error"]["message"], "namespaces were removed");
        let got = text_of(
            &tool(port, "graph_node_get", json!({"graph": "default", "id": id})).await,
        );
        assert_eq!(got["id"], id, "{got}");

        let (status, _) = call(
            port,
            "POST",
            "/v1/graphs/default/mutate?namespace=missing",
            Some(json!({"operations": [{"op": "write", "content": "Must not reach another project.", "category": "fact"}]})),
        )
        .await;
        assert_eq!(status, 400);
        let (status, refused) = call(
            port,
            "POST",
            "/v1/graphs/default/mutate",
            Some(json!({"namespace": "beta", "operations": [{"op": "write", "content": "x", "category": "fact"}]})),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(refused["error"]["code"], "invalid_request");

        let (status, page) = call(port, "GET", "/v1/graphs/default/nodes?limit=1", None).await;
        assert_eq!(status, 200, "{page}");
        let mut keys: Vec<&str> = page
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(keys, ["graph", "nodes", "revision"], "{page}");

        live.stop().await;
    });
}
