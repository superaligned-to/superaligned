use std::sync::{Arc, Mutex};

use bfm_core::log;
use bfm_server::{Backend, Call, Fail, Fut, McpCall, Out};
use bfm_tests::http_bridge::{Stub, boot, exchange, fixture, local_auth, parse, server_cfg, wire};
use serde_json::Value;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn sink(line: &str) {
    if let Ok(mut g) = LINES.lock() {
        g.push(line.to_owned());
    }
}

fn take() -> Vec<serde_json::Value> {
    let mut g = LINES.lock().unwrap_or_else(|p| p.into_inner());
    std::mem::take(&mut *g)
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

struct Logs(Stub);

impl Backend for Logs {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
        self.0.refresh()
    }
    fn routes(&self) -> &[&str] {
        self.0.routes()
    }
    fn call<'a>(&'a self, call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            log::warn("test", "inside call", &[]);
            self.0.call(call).await
        })
    }
    fn mcp<'a>(&'a self, call: &'a McpCall<'a>) -> Fut<'a, Result<Value, Fail>> {
        self.0.mcp(call)
    }
}

fn reqs(lines: &[serde_json::Value]) -> Vec<&serde_json::Value> {
    lines.iter().filter(|l| l["msg"] == "request").collect()
}

#[tokio::test]
async fn every_request_logs_one_access_line_with_its_id() {
    log::set_sink(Some(sink));
    let doc = fixture();
    let live = boot(local_auth(), Arc::new(Logs(Stub)), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let get = |target: &str, headers: Vec<(&str, &str)>| {
        let mut hs = vec![vec!["Host".to_owned(), host.clone()]];
        hs.extend(
            headers
                .into_iter()
                .map(|(k, v)| vec![k.to_owned(), v.to_owned()]),
        );
        serde_json::json!({ "method": "GET", "target": target, "headers": hs })
    };
    let send = |spec: serde_json::Value| {
        let (port, host) = (live.port, host.clone());
        async move { parse(&exchange(port, wire(&spec, &host)).await, &host) }
    };

    take();
    let res = send(get(
        "/v1/memories/m_1?q=secret",
        vec![
            ("Authorization", "Bearer tok_secret"),
            ("x-request-id", "abc-123"),
        ],
    ))
    .await;
    assert_eq!(res.status, 200);
    assert_eq!(
        res.headers.get("x-request-id").map(String::as_str),
        Some("abc-123")
    );
    let lines = take();
    let acc = reqs(&lines);
    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0]["route"], "GET /v1/memories/{id}");
    assert_eq!(acc[0]["method"], "GET");
    assert_eq!(acc[0]["status"], 200);
    assert!(acc[0]["latency_ms"].is_number());
    assert_eq!(acc[0]["namespace"], "team");
    assert_eq!(acc[0]["request_id"], "abc-123");
    let inner: Vec<_> = lines.iter().filter(|l| l["msg"] == "inside call").collect();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0]["request_id"], "abc-123");
    for l in &lines {
        let s = l.to_string();
        assert!(!s.contains("secret") && !s.contains("tok_secret"), "{s}");
    }

    for bad in ["a".repeat(129), "has space".to_owned()] {
        let res = send(get("/healthz", vec![("x-request-id", &bad)])).await;
        let echoed = res.headers.get("x-request-id").cloned().unwrap_or_default();
        assert_eq!(echoed.len(), 32);
        assert!(echoed.bytes().all(|b| b.is_ascii_hexdigit()));
        let lines = take();
        assert_eq!(reqs(&lines)[0]["request_id"], echoed.as_str());
    }
    let res = send(get("/healthz", vec![])).await;
    let echoed = res.headers.get("x-request-id").cloned().unwrap_or_default();
    assert_eq!(echoed.len(), 32);
    let lines = take();
    let acc = reqs(&lines);
    assert_eq!(acc[0]["request_id"], echoed.as_str());
    assert_eq!(acc[0]["route"], "GET /healthz");
    assert!(acc[0]["namespace"].is_null());

    let res = send(get("/nope/x", vec![])).await;
    assert_eq!(res.status, 404);
    let lines = take();
    let acc = reqs(&lines);
    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0]["route"], "other");
    assert_eq!(acc[0]["status"], 404);
    assert!(lines.iter().all(|l| !l.to_string().contains("/nope/x")));

    let res = send(get("/v1/memories/boom", vec![])).await;
    assert_eq!(res.status, 500);
    let id = res.headers.get("x-request-id").cloned().unwrap_or_default();
    assert_eq!(
        res.body,
        format!(r#"{{"error":{{"code":"internal","message":"internal error; request id {id}"}}}}"#)
    );
    let lines = take();
    assert!(
        lines
            .iter()
            .any(|l| l["msg"] == "request failed" && l["error"] == "boom"),
        "{lines:?}"
    );
    let acc = reqs(&lines);
    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0]["status"], 500);

    let spec = serde_json::json!({
        "method": "POST", "target": "/v1/ingest/stream",
        "headers": [["Host", &host], ["Content-Type", "application/x-ndjson"], ["x-request-id", "s-1"]],
        "body": "{\"content\":\"x\"}\n"
    });
    let res = send(spec).await;
    assert_eq!(
        res.headers.get("x-request-id").map(String::as_str),
        Some("s-1")
    );
    let lines = take();
    let acc = reqs(&lines);
    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0]["route"], "POST /v1/ingest/stream");
    assert_eq!(acc[0]["request_id"], "s-1");

    log::set_sink(None);
}
