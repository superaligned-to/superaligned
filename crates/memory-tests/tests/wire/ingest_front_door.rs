#![recursion_limit = "256"]

use std::time::{Duration, Instant};

use memory_core::js_json::JsonValue;
use memory_server::boot::{BootOpts, Booted, boot, runtime};
use memory_service::config::parse_config;
use memory_service::env_compat::Env;
use memory_tests::http_bridge::{exchange, parse, wire};
use memory_tests::temp_dir;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

struct Daemon {
    live: Booted,
    _dir: memory_tests::TempDir,
}

async fn fresh_database(url: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut config: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
    config.ssl_mode(tokio_postgres::config::SslMode::Disable);
    let (client, conn) = config
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!(
        "door_{nanos:x}_{}",
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    );
    client
        .execute(&format!("create database {name}"), &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let cut = url.rfind('/').unwrap_or(url.len());
    format!("{}/{name}", &url[..cut])
}

async fn start(extra: Value) -> Daemon {
    let dir = temp_dir("memory-ingest-door-");
    let mut cfg = json!({
        "data_dir": dir.path().to_string_lossy(),
        "storage_driver": "sqlite",
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
        "default_namespace": "alpha",
        "namespaces": [{"name": "alpha"}, {"name": "beta"}],
    });
    if let Some(url) = std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
    {
        cfg["storage_driver"] = json!("postgres");
        cfg["database_url"] = json!(fresh_database(&url).await);
    }
    if let (Some(base), Some(more)) = (cfg.as_object_mut(), extra.as_object()) {
        for (k, v) in more {
            base.insert(k.clone(), v.clone());
        }
    }
    let raw = JsonValue::from_json_str(&cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    Daemon { live, _dir: dir }
}

struct Res {
    status: u16,
    headers: std::collections::BTreeMap<String, String>,
    body: Value,
}

async fn call(port: u16, method: &str, target: &str, body: Option<&str>, ct: &str) -> Res {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({"method": method, "target": target, "headers": [["Host", "{host}"]]});
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", ct]));
        spec["body"] = Value::String(b.to_owned());
    }
    let raw = exchange(port, wire(&spec, &host)).await;
    let res = parse(&raw, &host);
    Res {
        status: res.status,
        headers: res.headers,
        body: serde_json::from_str(&res.body).unwrap_or(Value::Null),
    }
}

async fn post(port: u16, target: &str, body: &Value) -> Res {
    call(
        port,
        "POST",
        target,
        Some(&body.to_string()),
        "application/json",
    )
    .await
}

async fn queue_stats(port: u16) -> Value {
    call(port, "GET", "/v1/ingest-queue/stats", None, "")
        .await
        .body["queue"]
        .clone()
}

fn turn(n: usize) -> Value {
    json!({
        "source": "test-suite",
        "kind": "turn",
        "externalId": format!("t-{n}"),
        "session": "s1",
        "payload": {"role": "user", "content": format!("the deploy window moves to Friday {n}")}
    })
}

fn statuses(res: &Res) -> Vec<String> {
    res.body["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["status"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn a_single_envelope_is_accepted_at_once_and_a_resend_is_a_duplicate() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let first = post(port, "/v1/ingest", &turn(1)).await;
        assert_eq!(first.status, 202, "{}", first.body);
        assert_eq!(statuses(&first), ["accepted"]);
        assert_eq!(first.body["accepted"], 1);
        assert!(first.body["credit"].as_u64().is_some_and(|c| c > 0));
        let again = post(port, "/v1/ingest", &turn(1)).await;
        assert_eq!(again.status, 202, "{}", again.body);
        assert_eq!(statuses(&again), ["duplicate"]);
        assert_eq!(
            again.body["results"][0]["id"],
            first.body["results"][0]["id"]
        );
        let stats = queue_stats(port).await;
        assert_eq!(stats["queued"], 1, "{stats}");
        d.live.stop().await;
    });
}

#[test]
fn a_batch_reports_each_item_and_answers_207_when_some_are_rejected() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let mut bad_kind = turn(2);
        bad_kind["kind"] = json!("telepathy");
        let mut future = turn(3);
        future["at"] = json!("2999-01-01T00:00:00.000Z");
        let mut no_session = turn(4);
        no_session.as_object_mut().map(|o| o.remove("session"));
        let mut bad_role = turn(5);
        bad_role["payload"]["role"] = json!("robot");
        let res = post(
            port,
            "/v1/ingest",
            &json!({"items": [turn(1), bad_kind, future, no_session, bad_role]}),
        )
        .await;
        assert_eq!(res.status, 207, "{}", res.body);
        assert_eq!(
            statuses(&res),
            ["accepted", "rejected", "rejected", "rejected", "rejected"]
        );
        let reasons: Vec<&str> = res.body["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["reason"].as_str())
            .collect();
        assert_eq!(
            reasons,
            [
                "kind_invalid",
                "at_in_future",
                "session_missing",
                "role_invalid"
            ]
        );
        assert_eq!(queue_stats(port).await["queued"], 1);

        let all_bad = post(port, "/v1/ingest", &json!({"items": [{"kind": "turn"}]})).await;
        assert_eq!(all_bad.status, 422, "{}", all_bad.body);
        assert_eq!(all_bad.body["results"][0]["reason"], "source_missing");

        let broken = call(
            port,
            "POST",
            "/v1/ingest",
            Some("{not json"),
            "application/json",
        )
        .await;
        assert_eq!(broken.status, 400, "{}", broken.body);
        let empty = post(port, "/v1/ingest", &json!({"items": []})).await;
        assert_eq!(empty.status, 400, "{}", empty.body);
        d.live.stop().await;
    });
}

#[test]
fn oversized_bodies_and_batches_are_refused_with_413() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({"ingest_max_batch": 2, "ingest_max_body_bytes": 2048})).await;
        let port = d.live.port();
        let many = post(
            port,
            "/v1/ingest",
            &json!({"items": [turn(1), turn(2), turn(3)]}),
        )
        .await;
        assert_eq!(many.status, 413, "{}", many.body);
        let mut big = turn(1);
        big["payload"]["content"] = json!("x".repeat(4096));
        let large = post(port, "/v1/ingest", &json!({"items": [big]})).await;
        assert_eq!(large.status, 413, "{}", large.body);
        assert_eq!(queue_stats(port).await["queued"], 0);
        d.live.stop().await;
    });
}

#[test]
fn a_full_queue_answers_429_with_retry_after() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({"ingest_queue_max_depth": 2})).await;
        let port = d.live.port();
        let ok = post(port, "/v1/ingest", &json!({"items": [turn(1), turn(2)]})).await;
        assert_eq!(ok.status, 202, "{}", ok.body);
        assert_eq!(ok.body["credit"], 0, "{}", ok.body);
        let full = post(port, "/v1/ingest", &json!({"items": [turn(3)]})).await;
        assert_eq!(full.status, 429, "{}", full.body);
        assert!(
            full.headers.contains_key("retry-after"),
            "{:?}",
            full.headers
        );
        assert_eq!(queue_stats(port).await["queued"], 2);
        d.live.stop().await;
    });
}

#[test]
fn items_land_in_the_namespace_the_request_names() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let beta = post(port, "/v1/ingest?namespace=beta", &turn(1)).await;
        assert_eq!(beta.status, 202, "{}", beta.body);
        let alpha = call(port, "GET", "/v1/ingest-queue?namespace=alpha", None, "").await;
        let in_beta = call(port, "GET", "/v1/ingest-queue?namespace=beta", None, "").await;
        assert_eq!(
            alpha.body["items"].as_array().map(Vec::len),
            Some(0),
            "{}",
            alpha.body
        );
        assert_eq!(
            in_beta.body["items"].as_array().map(Vec::len),
            Some(1),
            "{}",
            in_beta.body
        );
        let nope = post(port, "/v1/ingest?namespace=gamma", &turn(1)).await;
        assert_eq!(nope.status, 404, "{}", nope.body);
        let inline = post(
            port,
            "/v1/ingest",
            &json!({"namespace": "beta", "items": [turn(2)]}),
        )
        .await;
        assert_eq!(inline.status, 400, "{}", inline.body);
        d.live.stop().await;
    });
}

#[test]
fn a_fact_becomes_a_memory_through_the_worker() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let fact = json!({
            "source": "billing",
            "kind": "fact",
            "externalId": "inv-1",
            "payload": {"content": "The invoice export runs nightly at 02:00.", "category": "fact"}
        });
        let res = post(port, "/v1/ingest", &fact).await;
        assert_eq!(res.status, 202, "{}", res.body);
        until("the fact to be written", || async {
            let list = call(port, "GET", "/v1/memories?namespace=alpha", None, "").await;
            list.body
                .to_string()
                .contains("invoice export runs nightly")
        })
        .await;
        until("the fact item to be done", || async {
            queue_stats(port).await["done"] == 1
        })
        .await;
        let again = post(port, "/v1/ingest", &fact).await;
        assert_eq!(statuses(&again), ["duplicate"]);
        let missing = post(
            port,
            "/v1/ingest",
            &json!({"source": "billing", "kind": "fact", "payload": {"content": "no category"}}),
        )
        .await;
        assert_eq!(missing.body["results"][0]["reason"], "category_missing");
        d.live.stop().await;
    });
}

#[test]
fn a_document_is_handed_to_the_import_worker_and_a_path_source_is_refused() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let doc = json!({
            "source": "wiki",
            "kind": "document",
            "externalId": "page-9",
            "payload": {"title": "Runbook", "text": "Restart the worker, then clear the stale lease rows."}
        });
        let res = post(port, "/v1/ingest", &doc).await;
        assert_eq!(res.status, 202, "{}", res.body);
        until("the document item to be handled", || async {
            queue_stats(port).await["done"] == 1
        })
        .await;
        let stats = queue_stats(port).await;
        assert_eq!(stats["done"], 1, "{stats}");
        let path = post(
            port,
            "/v1/ingest",
            &json!({"source": "wiki", "kind": "document", "payload": {"source": {"kind": "path", "value": "/etc/passwd"}}}),
        )
        .await;
        assert_eq!(path.body["results"][0]["reason"], "document_source_unsupported");
        d.live.stop().await;
    });
}

#[test]
fn an_event_enters_the_ingest_log_and_is_never_extracted() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let event = json!({
            "source": "ci",
            "kind": "event",
            "externalId": "run-77",
            "session": "ci-runs",
            "payload": {"text": "build 77 passed on main"}
        });
        let res = post(port, "/v1/ingest", &event).await;
        assert_eq!(res.status, 202, "{}", res.body);
        let stats = queue_stats(port).await;
        assert_eq!(
            (stats["queued"].as_u64(), stats["claimed"].as_u64()),
            (Some(0), Some(0))
        );
        assert_eq!(stats["done"], 1, "{stats}");
        let log = call(port, "GET", "/v1/ingest-log?stage=observed", None, "").await;
        assert!(log.body.to_string().contains("ci-runs"), "{}", log.body);
        assert_eq!(
            statuses(&post(port, "/v1/ingest", &event).await),
            ["duplicate"]
        );
        d.live.stop().await;
    });
}

#[test]
fn a_large_batch_is_accepted_in_one_request() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let items: Vec<Value> = (0..500)
            .map(|n| {
                json!({"source": "bulk", "kind": "event", "externalId": format!("e-{n}"), "payload": {"text": format!("event {n}")}})
            })
            .collect();
        let res = post(port, "/v1/ingest", &json!({ "items": items })).await;
        assert_eq!(res.status, 202, "{}", res.body.to_string().chars().take(300).collect::<String>());
        assert_eq!(res.body["accepted"], 500);
        assert_eq!(queue_stats(port).await["done"], 500);
        d.live.stop().await;
    });
}

fn chunk(text: &str) -> Vec<u8> {
    format!("{:x}\r\n{text}\r\n", text.len()).into_bytes()
}

fn decoded(raw: &[u8]) -> String {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(raw.len(), |i| i + 4);
    let mut rest = &raw[split..];
    let mut out = String::new();
    loop {
        let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size =
            usize::from_str_radix(std::str::from_utf8(&rest[..eol]).unwrap_or("0").trim(), 16)
                .unwrap_or(0);
        if size == 0 || rest.len() < eol + 2 + size {
            return out;
        }
        out.push_str(&String::from_utf8_lossy(&rest[eol + 2..eol + 2 + size]));
        rest = &rest[(eol + 2 + size + 2).min(rest.len())..];
    }
}

async fn read_until(stream: &mut TcpStream, raw: &mut Vec<u8>, needle: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while !decoded(raw).contains(needle) {
        assert!(
            Instant::now() < end,
            "never saw {needle} in {}",
            decoded(raw)
        );
        let mut buf = [0u8; 4096];
        if let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await
        {
            assert!(n > 0, "closed before {needle}: {}", decoded(raw));
            raw.extend_from_slice(&buf[..n]);
        }
    }
}

#[test]
fn a_stream_acks_lines_while_the_request_is_open_and_survives_bad_lines() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let head = format!(
            "POST /v1/ingest/stream?namespace=alpha HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap_or_else(|e| panic!("{e}"));
        let event = |n: usize| {
            json!({"source": "ci", "kind": "event", "externalId": format!("s-{n}"), "payload": {"text": format!("step {n}")}}).to_string()
        };
        let first = format!("{}\nthis is not json\n{}\n", event(1), event(2));
        stream.write_all(&chunk(&first)).await.unwrap_or_else(|e| panic!("{e}"));
        let mut raw = Vec::new();
        read_until(&mut stream, &mut raw, "\"credit\"").await;
        let seen = decoded(&raw);
        assert!(raw.starts_with(b"HTTP/1.1 200"), "{}", String::from_utf8_lossy(&raw));
        assert!(seen.contains("\"line\":1,\"status\":\"accepted\"") || seen.contains("\"status\":\"accepted\""), "{seen}");
        assert!(seen.contains("json_invalid"), "{seen}");
        let second = format!("{}\n{}", event(3), event(1));
        stream.write_all(&chunk(&second)).await.unwrap_or_else(|e| panic!("{e}"));
        stream.write_all(b"0\r\n\r\n").await.unwrap_or_else(|e| panic!("{e}"));
        read_until(&mut stream, &mut raw, "\"done\"").await;
        let seen = decoded(&raw);
        let last = seen.lines().last().unwrap_or_default();
        let done: Value = serde_json::from_str(last).unwrap_or(Value::Null);
        assert_eq!(done["done"], true, "{seen}");
        assert_eq!(done["lines"], 5, "{seen}");
        assert_eq!(done["accepted"], 3, "{seen}");
        assert_eq!(done["duplicate"], 1, "{seen}");
        assert_eq!(done["rejected"], 1, "{seen}");
        d.live.stop().await;
    });
}

#[test]
fn a_stream_stops_at_its_item_limit_and_refuses_a_foreign_content_type() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({"ingest_stream_max_items": 2})).await;
        let port = d.live.port();
        let lines: String = (0..4)
            .map(|n| {
                json!({"source": "ci", "kind": "event", "externalId": format!("m-{n}"), "payload": {"text": "x"}}).to_string() + "\n"
            })
            .collect();
        let host = format!("127.0.0.1:{port}");
        let spec = json!({"method": "POST", "target": "/v1/ingest/stream", "headers": [["Host", "{host}"], ["Content-Type", "application/x-ndjson"]], "body": lines});
        let raw = parse(&exchange(port, wire(&spec, &host)).await, &host);
        assert!(raw.body.contains("stream_item_limit"), "{}", raw.body);
        assert!(raw.body.contains("\"done\":false"), "{}", raw.body);
        let wrong = call(port, "POST", "/v1/ingest/stream", Some(&lines), "text/plain").await;
        assert_eq!(wrong.status, 400, "{}", wrong.body);
        d.live.stop().await;
    });
}

#[test]
fn the_mcp_ingest_tool_enqueues_a_batch() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({})).await;
        let port = d.live.port();
        let rpc = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "ingest", "arguments": {"items": [turn(1), turn(2)]}}});
        let res = post(port, "/mcp", &rpc).await;
        assert_eq!(res.status, 200, "{}", res.body);
        let text = res.body["result"]["content"][0]["text"].as_str().unwrap_or_default();
        let out: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        assert_eq!(out["accepted"], 2, "{out}");
        assert_eq!(queue_stats(port).await["queued"], 2);
        d.live.stop().await;
    });
}

#[test]
fn an_idle_stream_is_closed_with_a_notice() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start(json!({"ingest_stream_idle_secs": 1})).await;
        let port = d.live.port();
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let head = format!(
            "POST /v1/ingest/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        stream
            .write_all(head.as_bytes())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mut raw = Vec::new();
        read_until(&mut stream, &mut raw, "idle_timeout").await;
        assert!(decoded(&raw).contains("\"done\":false"), "{}", decoded(&raw));
        d.live.stop().await;
    });
}
