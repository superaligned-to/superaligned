#![recursion_limit = "256"]

use std::path::PathBuf;
use std::time::Instant;

use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, boot, runtime};
use bfm_service::config::parse_config;
use bfm_store::port::StateStore as _;
use bfm_store::postgres::{PostgresOptions, open_postgres_storage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, bind_state_store};
use bfm_store::testing::database_url;
use bfm_store::vectors::AnyVectorStore;
use bfm_tests::http_bridge::{exchange, parse, wire};
use serde_json::Value;
use serde_json::json;

const NS: &str = "team";

fn rss_mb() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    out.parse::<u64>().unwrap_or(0) / 1024
}

fn line(i: u64, at: &str) -> String {
    let group = i / 4;
    let (stage, verdict, text) = match i % 4 {
        0 => (
            "observed",
            None,
            Some("lorem ipsum dolor sit amet ".repeat(20)),
        ),
        1 => ("buffer", Some("flushed"), None),
        2 => ("extraction", None, None),
        _ => (
            "persist",
            Some(if group.is_multiple_of(3) {
                "written"
            } else {
                "duplicate"
            }),
            None,
        ),
    };
    let mut v = json!({
        "at": at,
        "namespace": NS,
        "sessionKey": format!("s{}", group % 400),
        "observationId": format!("obs-{group}"),
        "stage": stage,
    });
    if let Some(verdict) = verdict {
        v["verdict"] = json!(verdict);
    }
    if stage == "extraction" {
        v["facts"] = json!(2);
        v["model"] = json!("m");
        v["latencyMs"] = json!(900);
    }
    if let Some(text) = text {
        v["text"] = json!(text);
        v["role"] = json!("user");
    }
    format!("{v}\n")
}

async fn get(port: u16, target: &str) -> (f64, usize) {
    let host = format!("127.0.0.1:{port}");
    let spec = json!({"method": "GET", "target": target, "headers": [["Host", "{host}"]]});
    let t = Instant::now();
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    (t.elapsed().as_secs_f64(), res.body.len())
}

#[test]
#[ignore = "builds a 900k-entry store; run with --ignored --nocapture"]
fn queue_reads_on_a_large_store() {
    let n: u64 = std::env::var("ENTRIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(900_000);
    let key = std::env::var("QUEUE_KEY").unwrap_or_else(|_| format!("{NS}/ingest-log.jsonl"));
    let phase = std::env::var("PHASE").unwrap_or_default();
    let dir: PathBuf = std::env::var("DIR").map_or_else(
        |_| std::env::temp_dir().join(format!("memory-queue-scale-{}", std::process::id())),
        PathBuf::from,
    );
    let _ = std::fs::create_dir_all(&dir);
    runtime().unwrap_or_else(|e| panic!("{e}")).block_on(async {
        let now = std::env::var("NOW_MS")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis()) as f64
            });
        let span = 14.0 * 86_400_000.0;
        if phase != "read" {
            let store = open_postgres_storage(PostgresOptions {
                url: database_url(),
                ..PostgresOptions::default()
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
            let vectors = ensure_vector_schema(&store)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let state = store.state();
            let _bound = bind_state_store(
                &dir,
                AnyStateStore::Postgres(state.clone()),
                Some(AnyVectorStore::Postgres(vectors)),
            );
            if phase == "open" {
                println!("opened, rss {} MB", rss_mb());
                return;
            }
            if phase == "sweep" {
                for pass in 1..=2 {
                    let t = Instant::now();
                    let out = bfm_service::ingest_log_sweep::sweep_logs(
                        &dir,
                        &[NS.to_owned()],
                        7,
                        30,
                        now,
                        None,
                        None,
                    )
                    .await;
                    println!(
                        "sweep pass {pass}: {:?} in {:.2}s",
                        out.iter()
                            .map(|o| (o.stripped, o.removed))
                            .collect::<Vec<_>>(),
                        t.elapsed().as_secs_f64()
                    );
                }
                return;
            }
            let t = Instant::now();
            if phase == "stats" {
            } else if phase == "whole" {
                let mut body = String::new();
                for i in 0..n {
                    let ms = now - span + span * (i as f64) / (n as f64);
                    let at = bfm_core::temporal::iso_instant(ms).unwrap_or_default();
                    body.push_str(&line(i, &at));
                }
                state
                    .write(&key, &body)
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                drop(body);
                for i in n..n + 47 {
                    let at = bfm_core::temporal::iso_instant(now - 1000.0 + (i - n) as f64)
                        .unwrap_or_default();
                    state
                        .append(&key, &line(i, &at))
                        .await
                        .unwrap_or_else(|e| panic!("{e}"));
                }
            } else {
                for i in 0..n {
                    let ms = now - span + span * (i as f64) / (n as f64);
                    let at = bfm_core::temporal::iso_instant(ms).unwrap_or_default();
                    state
                        .append(&key, &line(i, &at))
                        .await
                        .unwrap_or_else(|e| panic!("{e}"));
                }
            }
            if phase != "stats" {
                println!("generated {n} entries in {:.1}s", t.elapsed().as_secs_f64());
            }
            if phase == "whole" {
                return;
            }
            let t = Instant::now();
            bfm_service::overview_stats::rebuild_ingest(&dir, NS)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            println!("rollup rebuilt in {:.1}s", t.elapsed().as_secs_f64());
            if phase == "stats" {
                return;
            }
        }
        let raw = serde_json::from_str::<Value>(
            &json!({
                "data_dir": dir.to_string_lossy(),
                "storage_driver": "postgres",
                "database_url": database_url(),
                "embedding_driver": "none",
                "listen_address": "127.0.0.1",
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&raw, &Env::new(), "/home/bench").unwrap_or_else(|e| panic!("{e:?}"));
        let t = Instant::now();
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
        println!("boot {:.1}s rss {} MB", t.elapsed().as_secs_f64(), rss_mb());
        let port = live.port();
        let week = bfm_core::temporal::iso_instant(now - 7.0 * 86_400_000.0).unwrap_or_default();
        for (name, target) in [
            ("activity 24h", "/v1/activity".to_owned()),
            ("activity 7d", format!("/v1/activity?since={week}")),
            ("ingest-log/health", "/v1/ingest-log/health".to_owned()),
            ("overview", "/v1/overview".to_owned()),
            ("ingest-log page", "/v1/ingest-log?limit=50".to_owned()),
        ] {
            let (cold, bytes) = get(port, &target).await;
            let (warm, _) = get(port, &target).await;
            println!(
                "{name:<22} cold {cold:>7.3}s warm {warm:>7.3}s ({bytes} B) rss {} MB",
                rss_mb()
            );
        }
        live.stop().await;
    });
    if std::env::var("DIR").is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
