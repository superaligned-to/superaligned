#![recursion_limit = "256"]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, boot, runtime};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::{Value, json};

async fn call(port: u16, method: &str, target: &str, body: Option<&Value>) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({"method": method, "target": target, "headers": [["Host", "{host}"]]});
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    (
        res.status,
        serde_json::from_str(&res.body).unwrap_or(Value::Null),
    )
}

fn worker_off(res: &(u16, Value)) {
    assert_eq!(res.0, 503, "{}", res.1);
    assert_eq!(res.1["error"]["code"], "unavailable", "{}", res.1);
    let msg = res.1["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("worker not running"), "{msg}");
}

#[test]
fn a_server_without_a_worker_or_a_model_serves_memory_and_refuses_ingestion() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let hits = Arc::new(AtomicUsize::new(0));
        let sink = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let sink_port = sink.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
        let counter = Arc::clone(&hits);
        let accept = tokio::spawn(async move {
            while sink.accept().await.is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });

        let dir = temp_dir("memory-no-worker-");
        let raw = json!({
            "data_dir": dir.path().to_string_lossy(),
            "storage_driver": "postgres",
            "database_url": dir.database_url(),
            "embedding_driver": "none",
            "listen_address": "127.0.0.1",
            "llm_base_url": format!("http://127.0.0.1:{sink_port}/v1"),
        });
        let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
        let live = boot(
            cfg,
            BootOpts {
                port: Some(0),
                env: Some(Env::new()),
                no_worker: true,
                ..BootOpts::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let port = live.port();

        let fact = "The billing service stores invoices in PostgreSQL.";
        let (status, written) = call(
            port,
            "POST",
            "/v1/graphs/default/mutate",
            Some(&json!({"operations": [{"op": "write", "content": fact, "category": "decision"}]})),
        )
        .await;
        assert_eq!(status, 200, "{written}");
        let id = written["results"][0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{written}"));
        let (status, got) = call(port, "GET", &format!("/v1/graphs/default/nodes/{id}"), None).await;
        assert_eq!(status, 200, "{got}");
        let (status, graph) = call(port, "GET", "/v1/graph", None).await;
        assert_eq!(status, 200, "{graph}");
        let (status, recalled) = call(
            port,
            "POST",
            "/v1/recalls",
            Some(&json!({"prompt": "Where does billing store invoices?", "withMemories": true})),
        )
        .await;
        assert_eq!(status, 200, "{recalled}");
        assert!(recalled.to_string().contains(fact), "{recalled}");

        let turn = json!({"source": "t", "kind": "turn", "externalId": "t-1", "session": "s1",
            "payload": {"role": "user", "content": "the deploy window moves to Friday"}});
        worker_off(
            &call(
                port,
                "POST",
                "/v1/turns",
                Some(&json!({"sessionKey": "s1", "role": "user", "content": "hello"})),
            )
            .await,
        );
        worker_off(&call(port, "POST", "/v1/ingest", Some(&turn)).await);
        let host = format!("127.0.0.1:{port}");
        let spec = json!({"method": "POST", "target": "/v1/ingest/stream", "headers": [["Host", "{host}"], ["Content-Type", "application/x-ndjson"]], "body": format!("{turn}\n")});
        let streamed = parse(&exchange(port, wire(&spec, &host)).await, &host);
        assert!(streamed.body.contains("\"status\":\"rejected\""), "{}", streamed.body);
        assert!(streamed.body.contains("\"reason\":\"unavailable\""), "{}", streamed.body);
        worker_off(&call(port, "POST", "/v1/imports", Some(&json!({}))).await);
        worker_off(&call(port, "POST", "/v1/ingest-queue/retry", Some(&json!({}))).await);

        let rpc = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "turn_observe",
            "arguments": {"sessionKey": "s1", "role": "user", "content": "hello"}}});
        let (_, res) = call(port, "POST", "/mcp", Some(&rpc)).await;
        assert_eq!(res["error"]["data"]["code"], "unavailable", "{res}");
        assert!(res.to_string().contains("worker not running"), "{res}");

        live.stop().await;
        accept.abort();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn a_started_server_records_the_ontology_its_default_graph_resolved() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let dir = temp_dir("memory-default-ontology-");
        let graphs = bfm_store::postgres::Graphs::new(dir.store().clone());
        let recorded = || async {
            let listed = graphs.list().await.unwrap_or_else(|e| panic!("{e}"));
            let default = listed
                .iter()
                .find(|g| g.name == "default")
                .unwrap_or_else(|| panic!("default graph missing: {listed:?}"));
            default.ontology.clone()
        };
        assert_eq!(recorded().await, None);

        let raw = json!({
            "data_dir": dir.path().to_string_lossy(),
            "storage_driver": "postgres",
            "database_url": dir.database_url(),
            "embedding_driver": "none",
            "listen_address": "127.0.0.1",
            "profiles": ["coding"],
        });
        let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
        let live = boot(
            cfg,
            BootOpts {
                port: Some(0),
                env: Some(Env::new()),
                no_worker: true,
                ..BootOpts::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            recorded().await,
            Some(vec!["default".to_owned(), "coding".to_owned()])
        );
        live.stop().await;
    });
}
