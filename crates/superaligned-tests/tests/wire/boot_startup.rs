#![recursion_limit = "256"]

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::service::DeriveHook;
use superaligned_engine::store::postgres::Graphs;
use superaligned_engine::store::schema::DEFAULT_GRAPH;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::temp_dir;
use tokio::sync::Notify;

async fn call(port: u16, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({
        "method": method,
        "target": target,
        "headers": [["Host", "{host}"]],
    });
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    let raw = exchange(port, wire(&spec, &host)).await;
    let res = parse(&raw, &host);
    let parsed = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    (res.status, parsed)
}

#[tokio::test]
async fn boot_serves_healthz_early_reports_warming_and_recovers_after_derive() {
    let dir = temp_dir("memory-boot-startup-");
    let graphs = Graphs::new(dir.store().clone());
    let side = "sidegraph";
    graphs
        .create_graph(side)
        .await
        .unwrap_or_else(|e| panic!("create side graph: {e}"));

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_hook = Arc::clone(&entered);
    let release_hook = Arc::clone(&release);
    let before_derive: DeriveHook = Arc::new(move |name: &str| {
        let block = name == DEFAULT_GRAPH;
        let entered = Arc::clone(&entered_hook);
        let release = Arc::clone(&release_hook);
        Box::pin(async move {
            if block {
                entered.notify_one();
                release.notified().await;
            }
        })
    });

    let raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));

    let boot_at = Instant::now();
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            warm_wait: Some(Duration::from_millis(150)),
            before_derive: Some(before_derive),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        boot_at.elapsed() < Duration::from_secs(5),
        "boot blocked before listening: {:?}",
        boot_at.elapsed()
    );
    let port = live.port();

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap_or_else(|_| panic!("default graph never entered derive hook"));

    let (status, healthz) = call(port, "GET", "/healthz", None).await;
    assert_eq!(status, 200, "{healthz}");
    assert_eq!(healthz["ok"], true, "{healthz}");
    assert_eq!(healthz["startup"]["state"], "starting", "{healthz}");
    let warming: Vec<&str> = healthz["startup"]["warming"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warming.contains(&DEFAULT_GRAPH),
        "expected default in warming: {healthz}"
    );
    let early_phases: Vec<&str> = healthz["startup"]["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(
        early_phases.contains(&"listen"),
        "expected listen phase already logged: {healthz}"
    );
    assert!(
        !early_phases.contains(&"derive"),
        "derive should still be running: {healthz}"
    );

    let (status, readyz) = call(port, "GET", "/readyz", None).await;
    assert_eq!(status, 503, "{readyz}");
    assert_eq!(readyz["ok"], false, "{readyz}");
    assert_eq!(readyz["reason"], "warming", "{readyz}");

    let (status, recall_warming) =
        call(port, "POST", "/v1/recalls", Some(json!({"prompt": "hi"}))).await;
    assert_eq!(status, 503, "{recall_warming}");
    assert_eq!(
        recall_warming["error"]["code"], "warming",
        "{recall_warming}"
    );

    let side_path = format!("/v1/graphs/{side}/nodes");
    let side_deadline = Instant::now() + Duration::from_secs(10);
    let side_nodes = loop {
        let (status, body) = call(port, "GET", &side_path, None).await;
        if status == 200 {
            break body;
        }
        assert_eq!(body["error"]["code"], "warming", "{body}");
        assert!(
            Instant::now() < side_deadline,
            "other graph must not be blocked by default derive: {body}"
        );
    };
    assert_eq!(side_nodes["graph"], side, "{side_nodes}");

    release.notify_one();

    let deadline = Instant::now() + Duration::from_secs(10);
    let ready_healthz = loop {
        let (st, body) = call(port, "GET", "/healthz", None).await;
        assert_eq!(st, 200, "{body}");
        if body["startup"]["state"] == "ready" {
            break body;
        }
        assert!(
            Instant::now() < deadline,
            "server did not reach ready state in time: {body}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let warming_done: Vec<&str> = ready_healthz["startup"]["warming"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(warming_done.is_empty(), "{ready_healthz}");

    let phases: Vec<&str> = ready_healthz["startup"]["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["name"].as_str())
        .collect();
    for expected in [
        "store open",
        "listen",
        "ontology",
        "open",
        "derive",
        "warm projection",
    ] {
        assert!(
            phases.contains(&expected),
            "missing phase {expected:?} in {ready_healthz}"
        );
    }
    let listen_pos = phases.iter().position(|p| *p == "listen");
    let derive_pos = phases.iter().position(|p| *p == "derive");
    let warm_pos = phases.iter().position(|p| *p == "warm projection");
    assert!(
        listen_pos < derive_pos && derive_pos < warm_pos,
        "unexpected phase order: {phases:?}"
    );

    let (status, readyz) = call(port, "GET", "/readyz", None).await;
    assert_eq!(status, 200, "{readyz}");
    assert_eq!(readyz, json!({"ok": true}));

    let (status, recall_ok) = call(
        port,
        "POST",
        "/v1/recalls",
        Some(json!({"prompt": "hello"})),
    )
    .await;
    assert_eq!(status, 200, "{recall_ok}");
    assert!(recall_ok["context"].is_string(), "{recall_ok}");

    live.stop().await;
    graphs
        .drop_graph(side)
        .await
        .unwrap_or_else(|e| panic!("drop side graph: {e}"));
}

#[tokio::test]
async fn boot_reports_renamed_default_graph_in_startup_warming() {
    let dir = temp_dir("memory-boot-renamed-default-");
    let graphs = Graphs::new(dir.store().clone());
    graphs
        .update_graph(DEFAULT_GRAPH, Some("personal"), None)
        .await
        .unwrap_or_else(|e| panic!("rename default: {e}"));

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_hook = Arc::clone(&entered);
    let release_hook = Arc::clone(&release);
    let before_derive: DeriveHook = Arc::new(move |name: &str| {
        let block = name == "personal";
        let entered = Arc::clone(&entered_hook);
        let release = Arc::clone(&release_hook);
        Box::pin(async move {
            if block {
                entered.notify_one();
                release.notified().await;
            }
        })
    });

    let raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            warm_wait: Some(Duration::from_millis(150)),
            before_derive: Some(before_derive),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let port = live.port();

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap_or_else(|_| panic!("renamed default graph never entered derive hook"));

    let (status, healthz) = call(port, "GET", "/healthz", None).await;
    assert_eq!(status, 200, "{healthz}");
    let warming: Vec<&str> = healthz["startup"]["warming"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warming.contains(&"personal"),
        "expected personal in warming: {healthz}"
    );
    assert!(
        !warming.contains(&DEFAULT_GRAPH),
        "must not report hardcoded default in warming: {healthz}"
    );

    release.notify_one();
    for _ in 0..40 {
        let (st, _) = call(port, "GET", "/readyz", None).await;
        if st == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (st, _) = call(port, "GET", "/readyz", None).await;
    assert_eq!(st, 200);
    live.stop().await;
}

#[tokio::test]
async fn two_servers_started_at_once_on_an_empty_database_both_answer() {
    for _ in 0..5 {
        let dir = temp_dir("memory-boot-twins-");
        let raw = json!({
            "database_url": dir.database_url(),
            "listen_address": "127.0.0.1",
        });
        let start = || async {
            let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
            let opts = BootOpts {
                port: Some(0),
                ..BootOpts::default()
            };
            boot(cfg, opts).await.unwrap_or_else(|e| panic!("{e}"))
        };
        let (one, two) = tokio::join!(start(), start());
        for live in [&one, &two] {
            let (status, body) = call(live.port(), "GET", "/v1/graphs/default/schema", None).await;
            assert_eq!(status, 200, "{body}");
        }
        one.stop().await;
        two.stop().await;
    }
}
