#![recursion_limit = "256"]

use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, boot, runtime};
use bfm_service::config::parse_config;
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
fn stored_settings_refuse_the_start_and_print_what_to_copy() {
    let rt = runtime().unwrap_or_else(|error| panic!("{error}"));
    rt.block_on(async {
        let dir = temp_dir("memory-boot-stored-settings-");
        let raw = json!({
            "data_dir": dir.path().to_string_lossy(),
            "storage_driver": "postgres",
            "database_url": dir.database_url(),
            "listen_address": "127.0.0.1",
        });
        let cfg = parse_config(&raw, &Env::new(), "/home/test")
            .unwrap_or_else(|error| panic!("{error:?}"));
        bfm_store::registry::write_state_file(
            &dir.path().join("state").join("settings.toml"),
            "model_fast = \"m-stored\"\nllm_api_key = \"sk-stored\"\n",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let err = boot(
            cfg,
            BootOpts {
                port: Some(0),
                env: Some(Env::new()),
                ..BootOpts::default()
            },
        )
        .await
        .err()
        .map(|e| e.0)
        .unwrap_or_else(|| panic!("a stored settings document must refuse the start"));
        assert!(err.contains("model_fast = \"m-stored\""), "{err}");
        assert!(!err.contains("sk-stored"), "{err}");
        assert!(
            err.contains(".documents where key in ('state/settings.toml'"),
            "{err}"
        );
    });
}

#[test]
fn an_unknown_harness_event_is_refused() {
    let rt = runtime().unwrap_or_else(|error| panic!("{error}"));
    rt.block_on(async {
        let dir = temp_dir("memory-boot-harness-event-");
        let raw = serde_json::from_str::<Value>(
            &json!({
                "data_dir": dir.path().to_string_lossy(),
                "storage_driver": "postgres",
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
        let bad = tool(
            port,
            "turn_observe",
            json!({
                "sessionKey": "s",
                "role": "user",
                "content": "x",
                "harnessEvent": "session-end"
            }),
        )
        .await;
        assert!(
            bad["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("harnessEvent")),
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
                "storage_driver": "postgres",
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
                quiet: true,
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
        assert!(health["alerts"]["providers"].is_object(), "{health}");

        for (method, target, body) in [
            ("GET", "/v1/capabilities", None),
            ("PATCH", "/v1/settings", Some(json!({"llm_base_url": "http://x.test"}))),
            ("POST", "/v1/settings/connection-tests", Some(json!({}))),
        ] {
            let (status, gone) = call(port, method, target, body).await;
            assert_eq!(status, 404, "{method} {target}: {gone}");
        }
        for name in [
            "system_diagnostics",
            "settings_get",
            "ingest_log",
            "ingest_queue_stats",
            "recall_history",
            "activity",
            "document_list",
        ] {
            let res = tool(port, name, json!({})).await;
            assert!(res.get("error").is_none(), "{name}: {res}");
        }
        for section in ["health", "ingest"] {
            let res = tool(port, "system_diagnostics", json!({"section": section})).await;
            assert!(res.get("error").is_none(), "{section}: {res}");
        }
        let undo = tool(port, "correction_undo", json!({"id": "c-missing"})).await;
        assert!(undo["error"]["data"]["code"].is_string(), "{undo}");

        let written = text_of(
            &tool(
                port,
                "memory_write",
                json!({
                    "content": "The beta renderer uses an amber deployment marker.",
                    "category": "fact"
                }),
            )
            .await,
        );
        let id = written["id"]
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
        let refused = tool(port, "memory_get", json!({"namespace": "default", "id": id})).await;
        assert_eq!(
            refused["error"]["message"], "namespaces were removed",
            "{refused}"
        );

        let many = text_of(
            &tool(
                port,
                "memory_get",
                json!({"ids": [id, "mem-00000000000000000000aaaa"]}),
            )
            .await,
        );
        assert_eq!(many["items"].as_array().map(Vec::len), Some(1), "{many}");
        assert_eq!(many["missing"], json!(["mem-00000000000000000000aaaa"]));
        let both = tool(
            port,
            "memory_get",
            json!({"id": id, "ids": [id]}),
        )
        .await;
        assert!(both["error"].is_object(), "{both}");
        let counts = text_of(
            &tool(
                port,
                "memory_list",
                json!({"groupBy": "category"}),
            )
            .await,
        );
        assert!(counts["total"].as_u64().is_some_and(|n| n >= 1), "{counts}");
        let changes = tool(
            port,
            "memory_list",
            json!({"since": "2020-01-01T00:00:00.000Z"}),
        )
        .await;
        assert!(changes.get("error").is_none(), "{changes}");
        let bad = tool(port, "system_diagnostics", json!({"section": "nope"})).await;
        assert!(bad["error"].is_object(), "{bad}");
        let gone = tool(port, "system_health", json!({})).await;
        assert!(gone["error"].is_object(), "{gone}");

        let marker = "The beta project capture belongs only to beta.";
        let observed = text_of(
            &tool(
                port,
                "turn_observe",
                json!({
                    "sessionKey": "beta-capture",
                    "role": "user", "content": marker
                }),
            )
            .await,
        );
        assert_eq!(observed, json!({"extracted": 0}));
        let logged = bfm_service::ingest_log::read_log(dir.path(), "default", usize::MAX)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            logged
                .iter()
                .any(|entry| entry.stage == "observed" && entry.text.as_deref() == Some(marker))
        );

        for n in 0..5 {
            tool(
                port,
                "turn_observe",
                json!({
                    "sessionKey": "beta-capture",
                    "role": "user", "content": format!("{marker} turn {n}")
                }),
            )
            .await;
        }
        let queued = bfm_service::ingest_log::read_log(dir.path(), "default", usize::MAX)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .len();
        let mut seen = 0;
        let mut target = "/v1/ingest-log?limit=2".to_owned();
        loop {
            let (status, page) = call(port, "GET", &target, None).await;
            assert_eq!(status, 200, "{page}");
            let items = page["items"].as_array().map_or(0, Vec::len);
            assert!(items <= 2, "{page}");
            seen += items;
            match page["nextCursor"].as_str() {
                Some(next) => {
                    target = format!("/v1/ingest-log?limit=2&cursor={next}");
                }
                None => break,
            }
        }
        assert_eq!(seen, queued);
        let (status, bad) = call(
            port,
            "GET",
            "/v1/ingest-log?cursor=bm9wZQ",
            None,
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(bad["error"]["code"], "cursor_invalid");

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

        let (status, refused) = call(
            port,
            "POST",
            "/v1/turns",
            Some(json!({"sessionKey": "s", "role": "user", "content": "hi", "observedAt": "8 May, 2023"})),
        )
        .await;
        assert_eq!(status, 400, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("observedAt")),
            "{refused}"
        );
        live.stop().await;
    });
}
