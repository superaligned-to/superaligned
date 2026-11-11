#![recursion_limit = "256"]

use std::sync::Arc;
use std::time::{Duration, Instant};

use memory_core::js_json::JsonValue;
use memory_server::boot::{BootOpts, boot, runtime};
use memory_service::config::parse_config;
use memory_service::env_compat::Env;
use memory_tests::temp_dir;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

fn items_total() -> usize {
    std::env::var("MEMORY_BENCH_ITEMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000)
}
const BATCH: usize = 500;

fn item(prefix: &str, n: usize) -> Value {
    if std::env::var("MEMORY_BENCH_KIND").is_ok_and(|k| k == "event") {
        return json!({
            "source": "bench",
            "kind": "event",
            "externalId": format!("{prefix}-{n}"),
            "payload": {"text": format!("benchmark event {n}")}
        });
    }
    json!({
        "source": "bench",
        "kind": "turn",
        "externalId": format!("{prefix}-{n}"),
        "session": format!("s{}", n % 50),
        "payload": {
            "role": if n.is_multiple_of(2) { "user" } else { "assistant" },
            "content": format!("benchmark turn {n} about the deploy window and the release train"),
        }
    })
}

fn pct(lat: &mut [Duration], p: f64) -> f64 {
    lat.sort();
    let i = (((lat.len() as f64) * p).ceil() as usize).clamp(1, lat.len()) - 1;
    lat[i].as_secs_f64() * 1000.0
}

fn report(label: &str, items: usize, wall: Duration, mut lat: Vec<Duration>) {
    println!(
        "{label}: {items} items in {:.2}s = {:.0} items/s, ack p50 {:.1} ms p99 {:.1} ms max {:.1} ms",
        wall.as_secs_f64(),
        items as f64 / wall.as_secs_f64(),
        pct(&mut lat.clone(), 0.5),
        pct(&mut lat.clone(), 0.99),
        pct(&mut lat, 1.0),
    );
}

async fn database(url: &str) -> String {
    let mut config: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
    config.ssl_mode(tokio_postgres::config::SslMode::Disable);
    let (client, conn) = config
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let name = format!(
        "bench_{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    client
        .execute(&format!("create database {name}"), &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let cut = url.rfind('/').unwrap_or(url.len());
    format!("{}/{name}", &url[..cut])
}

async fn batches(port: u16, workers: usize, prefix: &str) {
    let http = reqwest::Client::new();
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = Instant::now();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let (http, next, prefix) = (http.clone(), Arc::clone(&next), prefix.to_owned());
        set.spawn(async move {
            let mut lat = Vec::new();
            loop {
                let from = next.fetch_add(BATCH, std::sync::atomic::Ordering::SeqCst);
                if from >= items_total() {
                    return lat;
                }
                let items: Vec<Value> = (from..from + BATCH).map(|n| item(&prefix, n)).collect();
                let body = json!({ "items": items }).to_string();
                let t = Instant::now();
                let res = http
                    .post(format!("http://127.0.0.1:{port}/v1/ingest"))
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(res.status().as_u16(), 202);
                let _ = res.bytes().await;
                lat.push(t.elapsed());
            }
        });
    }
    let mut lat = Vec::new();
    while let Some(r) = set.join_next().await {
        lat.extend(r.unwrap_or_else(|e| panic!("{e}")));
    }
    report(
        &format!("batch POST ({workers} clients, {BATCH}/request)"),
        items_total(),
        started.elapsed(),
        lat,
    );
}

async fn singles(port: u16) {
    let http = reqwest::Client::new();
    let mut lat = Vec::new();
    let started = Instant::now();
    for n in 0..3000 {
        let t = Instant::now();
        let res = http
            .post(format!("http://127.0.0.1:{port}/v1/ingest"))
            .header("content-type", "application/json")
            .body(item("single", n).to_string())
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(res.status().as_u16(), 202);
        let _ = res.bytes().await;
        lat.push(t.elapsed());
    }
    report("single POST (1 client)", 3000, started.elapsed(), lat);
}

fn chunk(text: &str) -> Vec<u8> {
    format!("{:x}\r\n{text}\r\n", text.len()).into_bytes()
}

async fn stream(port: u16, window: usize) {
    let mut sock = TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let head = format!(
        "POST /v1/ingest/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    sock.write_all(head.as_bytes())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (mut rd, mut wr) = sock.into_split();
    let sent = Arc::new(std::sync::Mutex::new(Vec::<Instant>::new()));
    let acked = Arc::new(std::sync::Mutex::new(Vec::<Duration>::new()));
    let credits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reader = {
        let (sent, acked, credits) = (Arc::clone(&sent), Arc::clone(&acked), Arc::clone(&credits));
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            let mut tail = String::new();
            let mut lines = 0usize;
            let mut seen = 0usize;
            loop {
                let n = rd.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                let now = Instant::now();
                let cut = tail.rfind('\n').map_or(0, |i| i + 1);
                let done: String = tail.drain(..cut).collect();
                let mut finished = false;
                for line in done.lines() {
                    if line.contains("\"status\"") {
                        lines += 1;
                    } else if line.contains("\"done\"") {
                        finished = true;
                    }
                }
                while (seen + 1) * BATCH <= lines {
                    let at = sent.lock().unwrap_or_else(|e| e.into_inner())[seen];
                    acked
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(now.duration_since(at));
                    seen += 1;
                    credits.store(seen, std::sync::atomic::Ordering::SeqCst);
                }
                if finished {
                    return;
                }
            }
        })
    };
    let started = Instant::now();
    let mut n = 0usize;
    let mut batches = 0usize;
    while n < items_total() {
        while batches.saturating_sub(credits.load(std::sync::atomic::Ordering::SeqCst)) >= window {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
        let body: String = (n..n + BATCH)
            .map(|i| item(&format!("stream{window}"), i).to_string() + "\n")
            .collect();
        sent.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Instant::now());
        wr.write_all(&chunk(&body))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        n += BATCH;
        batches += 1;
    }
    while credits.load(std::sync::atomic::Ordering::SeqCst) < batches {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let wall = started.elapsed();
    wr.write_all(b"0\r\n\r\n")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = reader.await;
    let lat = acked.lock().unwrap_or_else(|e| e.into_inner()).clone();
    report(
        &format!("stream (window {window} x {BATCH} lines)"),
        items_total(),
        wall,
        lat,
    );
}

#[test]
#[ignore = "benchmark: cargo test --release -p memory-tests --test wire_ingest_bench -- --ignored --nocapture"]
fn ingest_throughput() {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let dir = temp_dir("memory-ingest-bench-");
        let mut cfg = json!({
            "data_dir": dir.path().to_string_lossy(),
            "storage_driver": "sqlite",
            "embedding_driver": "none",
            "listen_address": "127.0.0.1",
            "default_namespace": "alpha",
            "namespaces": [{"name": "alpha"}],
            "ingest_queue_max_depth": 10_000_000,
            "ingest_max_batch": BATCH,
            "ingest_max_body_bytes": 16_777_216,
            "ingest_stream_max_items": 100_000_000,
        });
        let backend = match std::env::var("MEMORY_TEST_DATABASE_URL")
            .ok()
            .filter(|u| !u.is_empty())
        {
            Some(url) => {
                cfg["storage_driver"] = json!("postgres");
                cfg["database_url"] = json!(database(&url).await);
                "postgres"
            }
            None => "sqlite",
        };
        let raw = JsonValue::from_json_str(&cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));
        let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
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
        let port = live.port();
        println!("backend: {backend}");
        singles(port).await;
        batches(port, 1, "b1").await;
        batches(port, 4, "b4").await;
        stream(port, 1).await;
        stream(port, 4).await;
        live.stop().await;
    });
}
