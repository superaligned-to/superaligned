use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::env_of;
use superaligned_engine::core::log;
use superaligned_engine::core::telemetry::metrics::PROMETHEUS_CONTENT_TYPE;
use superaligned_engine::core::telemetry::trace_context::parse_traceparent;
use superaligned_engine::server::boot::{BootOpts, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::temp_dir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn log_sink(line: &str) {
    if let Ok(mut g) = LINES.lock() {
        g.push(line.to_owned());
    }
}

fn take_logs() -> Vec<Value> {
    let mut g = LINES.lock().unwrap_or_else(|p| p.into_inner());
    std::mem::take(&mut *g)
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

async fn mock_otlp_collector() -> (u16, Arc<Mutex<Vec<(String, Value)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind mock collector: {e}"));
    let port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("local_addr: {e}"))
        .port();
    let captured: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::clone(&captured);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                let mut header_end = None;
                let mut content_len = 0_usize;
                while let Ok(n) = stream.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        header_end = Some(pos + 4);
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                        let body = &buf[end..end + content_len];
                        if let Ok(doc) = serde_json::from_slice::<Value>(body) {
                            store
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push((head, doc));
                        }
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                        break;
                    }
                }
            });
        }
    });
    (port, captured)
}

async fn send_req(
    port: u16,
    method: &str,
    target: &str,
    headers: Vec<(&str, &str)>,
    body: Option<&Value>,
) -> superaligned_tests::http_bridge::Parsed {
    let host = format!("127.0.0.1:{port}");
    let mut hs = vec![vec!["Host".to_owned(), host.clone()]];
    for (k, v) in headers {
        hs.push(vec![k.to_owned(), v.to_owned()]);
    }
    let mut spec = json!({ "method": method, "target": target, "headers": hs });
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    parse(&exchange(port, wire(&spec, &host)).await, &host)
}

#[tokio::test(flavor = "multi_thread")]
async fn traceparent_otlp_export_and_prometheus_metrics_work_end_to_end() {
    let dir = temp_dir("wire-telemetry-");
    let (collector_port, captured) = mock_otlp_collector().await;
    let admin_token = "a".repeat(40);
    let reader_token = "r".repeat(40);

    let raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "name": "Admin"},
            {"id": "reader", "name": "Reader"}
        ],
        "tokens": [
            {
                "id": "t_admin",
                "user": "admin",
                "hash": token_hash(&admin_token),
                "catalog": ["admin", "graph-create"],
                "grants": {"*": ["read", "write", "erase", "lifecycle", "ontology-admin"]}
            },
            {
                "id": "t_reader",
                "user": "reader",
                "hash": token_hash(&reader_token),
                "grants": {"*": ["read"]}
            }
        ]
    });

    let collector_url = format!("http://127.0.0.1:{collector_port}");
    let env = env_of([
        ("SUPERALIGNED_METRICS_ADDRESS", "127.0.0.1:0"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", collector_url.as_str()),
        (
            "OTEL_EXPORTER_OTLP_HEADERS",
            "x-collector-key=secret_otlp_header_val",
        ),
        ("OTEL_SERVICE_NAME", "superaligned-wire-test"),
        ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=test"),
        ("OTEL_TRACES_SAMPLER_ARG", "1.0"),
    ]);
    let cfg = parse_config(&raw, &env).unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let api_port = live.port();
    let metrics_port = live
        .metrics_addr()
        .unwrap_or_else(|| panic!("expected dedicated metrics listener"))
        .port();

    let ready_by = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while send_req(api_port, "GET", "/readyz", vec![], None)
        .await
        .status
        != 200
    {
        assert!(
            std::time::Instant::now() < ready_by,
            "server never became ready"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    log::set_sink(Some(log_sink));
    take_logs();

    let admin_auth = format!("Bearer {admin_token}");
    let reader_auth = format!("Bearer {reader_token}");

    let unauth = send_req(api_port, "GET", "/v1/metrics", vec![], None).await;
    assert_eq!(unauth.status, 401);

    let forbidden = send_req(
        api_port,
        "GET",
        "/v1/metrics",
        vec![("Authorization", &reader_auth)],
        None,
    )
    .await;
    assert_eq!(forbidden.status, 403);

    let caller_trace_id = "4bf92f3577b34da6a3ce929d0e0e4736";
    let caller_parent_id = "00f067aa0ba902b7";
    let caller_tp = format!("00-{caller_trace_id}-{caller_parent_id}-01");

    let apply = send_req(
        api_port,
        "POST",
        "/v1/graphs/default/apply",
        vec![
            ("Authorization", &admin_auth),
            ("traceparent", &caller_tp),
            ("tracestate", "vendor=demo"),
        ],
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "SENTINEL_PRIVATE_CONTENT_XYZ uses Postgres.",
                "category": "decision"
            }]
        })),
    )
    .await;
    assert_eq!(apply.status, 200, "{}", apply.body);
    let echoed_tp = apply
        .headers
        .get("traceparent")
        .cloned()
        .unwrap_or_default();
    let (echoed_tid, echoed_sid, echoed_sampled) =
        parse_traceparent(&echoed_tp).unwrap_or_else(|| panic!("invalid traceparent: {echoed_tp}"));
    assert_eq!(echoed_tid, caller_trace_id);
    assert_ne!(echoed_sid, caller_parent_id);
    assert!(echoed_sampled);
    assert_eq!(
        apply.headers.get("tracestate").map(String::as_str),
        Some("vendor=demo")
    );

    let logs = take_logs();
    let apply_log = logs
        .iter()
        .find(|l| l["msg"] == "request" && l["route"] == "POST /v1/graphs/{graph}/apply")
        .unwrap_or_else(|| panic!("missing apply access log: {logs:?}"));
    assert_eq!(apply_log["trace_id"], caller_trace_id);
    assert_eq!(apply_log["span_id"], echoed_sid.as_str());

    let bad_tp_res = send_req(
        api_port,
        "GET",
        "/healthz",
        vec![(
            "traceparent",
            "ff-00000000000000000000000000000000-0000000000000000-01",
        )],
        None,
    )
    .await;
    assert_eq!(bad_tp_res.status, 200);
    let generated_tp = bad_tp_res
        .headers
        .get("traceparent")
        .cloned()
        .unwrap_or_default();
    assert!(parse_traceparent(&generated_tp).is_some(), "{generated_tp}");

    let recall = send_req(
        api_port,
        "POST",
        "/v1/recalls",
        vec![("Authorization", &admin_auth), ("traceparent", &caller_tp)],
        Some(&json!({ "prompt": "SENTINEL_PRIVATE_PROMPT_ABC" })),
    )
    .await;
    assert_eq!(recall.status, 200, "{}", recall.body);

    let mcp = send_req(
        api_port,
        "POST",
        "/mcp",
        vec![("Authorization", &admin_auth), ("traceparent", &caller_tp)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "search",
                "arguments": { "query": "SENTINEL_PRIVATE_MCP_QUERY" }
            }
        })),
    )
    .await;
    assert_eq!(mcp.status, 200, "{}", mcp.body);

    let admin_metrics = send_req(
        api_port,
        "GET",
        "/v1/metrics",
        vec![("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(admin_metrics.status, 200);
    assert_eq!(
        admin_metrics
            .headers
            .get("content-type")
            .map(String::as_str),
        Some(PROMETHEUS_CONTENT_TYPE)
    );
    for expected in [
        "superaligned_build_info{version=",
        "superaligned_http_requests_total{method=\"POST\",route=\"POST /v1/recalls\",status_class=\"2xx\"} 1",
        "superaligned_http_requests_total{method=\"POST\",route=\"POST /v1/graphs/{graph}/apply\",status_class=\"2xx\"} 1",
        "superaligned_http_requests_total{method=\"POST\",route=\"POST /mcp\",status_class=\"2xx\"} 1",
        "superaligned_recall_total{outcome=\"ok\"} 1",
        "superaligned_batch_ops_total{op=\"write\",outcome=\"ok\"} 1",
        "superaligned_mcp_calls_total{tool=\"search\",outcome=\"ok\"} 1",
        "superaligned_store_queries_total{op=\"locked_tx\",outcome=\"ok\"}",
    ] {
        assert!(
            admin_metrics.body.contains(expected),
            "missing `{expected}` in:\n{}",
            admin_metrics.body
        );
    }

    let dedicated = send_req(metrics_port, "GET", "/metrics", vec![], None).await;
    assert_eq!(dedicated.status, 200);
    assert_eq!(
        dedicated.headers.get("content-type").map(String::as_str),
        Some(PROMETHEUS_CONTENT_TYPE)
    );
    assert!(
        dedicated
            .body
            .contains("superaligned_recall_total{outcome=\"ok\"} 1")
    );

    let dedicated_health = send_req(metrics_port, "GET", "/healthz", vec![], None).await;
    assert_eq!(dedicated_health.status, 200);
    let dedicated_ready = send_req(metrics_port, "GET", "/readyz", vec![], None).await;
    assert_eq!(dedicated_ready.status, 200);
    let dedicated_405 = send_req(metrics_port, "POST", "/metrics", vec![], None).await;
    assert_eq!(dedicated_405.status, 405);
    let dedicated_404 = send_req(metrics_port, "GET", "/v1/graphs", vec![], None).await;
    assert_eq!(dedicated_404.status, 404);

    log::set_sink(None);
    live.stop().await;

    let batches = captured.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert!(
        !batches.is_empty(),
        "expected exported OTLP batches on shutdown"
    );
    assert!(
        batches.iter().any(|(head, _)| head
            .to_ascii_lowercase()
            .contains("x-collector-key: secret_otlp_header_val")),
        "missing custom OTLP header in captured requests"
    );

    let mut span_names: Vec<String> = Vec::new();
    let mut saw_caller_trace = false;
    for (_, doc) in &batches {
        let serialized = doc.to_string();
        assert!(
            !serialized.contains("SENTINEL_PRIVATE_CONTENT_XYZ"),
            "{serialized}"
        );
        assert!(
            !serialized.contains("SENTINEL_PRIVATE_PROMPT_ABC"),
            "{serialized}"
        );
        assert!(
            !serialized.contains("SENTINEL_PRIVATE_MCP_QUERY"),
            "{serialized}"
        );
        assert!(
            !serialized.contains("secret_otlp_header_val"),
            "{serialized}"
        );
        assert!(!serialized.contains(&admin_token), "{serialized}");
        let resource_attrs = &doc["resourceSpans"][0]["resource"]["attributes"];
        assert!(
            resource_attrs
                .as_array()
                .unwrap_or(&Vec::new())
                .iter()
                .any(|a| a["key"] == "service.name"
                    && a["value"]["stringValue"] == "superaligned-wire-test"),
            "{resource_attrs}"
        );
        for span in doc["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(name) = span["name"].as_str() {
                span_names.push(name.to_owned());
            }
            if span["traceId"] == caller_trace_id {
                saw_caller_trace = true;
            }
        }
    }
    assert!(
        saw_caller_trace,
        "missing caller trace_id in exported spans"
    );
    for expected_span in [
        "POST /v1/graphs/{graph}/apply",
        "memory.apply_batch",
        "POST /v1/recalls",
        "memory.recall",
        "POST /mcp",
        "mcp.call",
        "postgres.locked_tx",
    ] {
        assert!(
            span_names.iter().any(|s| s == expected_span),
            "missing span `{expected_span}` in {span_names:?}"
        );
    }
}
