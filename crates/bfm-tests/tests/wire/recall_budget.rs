#![recursion_limit = "256"]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, boot, runtime};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::Value;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

struct Response {
    status: u16,
    body: String,
    json: Option<Value>,
}

async fn request(port: u16, target: &str, body: Value) -> Response {
    let host = format!("127.0.0.1:{port}");
    let spec = json!({
        "method": "POST",
        "target": target,
        "headers": [["Host", host], ["Content-Type", "application/json"]],
        "body": body.to_string(),
    });
    let raw = exchange(port, wire(&spec, &host)).await;
    let response = parse(&raw, &host);
    let json = serde_json::from_str(&response.body).ok();
    Response {
        status: response.status,
        body: response.body,
        json,
    }
}

fn mcp_result(response: &Response) -> Option<Value> {
    let text = response
        .json
        .as_ref()?
        .get("result")?
        .get("content")?
        .get(0)?
        .get("text")?
        .as_str()?;
    serde_json::from_str(text).ok()
}

async fn read_request(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&chunk[..n]);
        let Some(split) = buf.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..split]).to_lowercase();
        let len = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if buf.len() >= split + 4 + len {
            return buf[split + 4..split + 4 + len].to_vec();
        }
    }
}

#[test]
#[allow(clippy::expect_used)]
fn recall_semantic_budget_validation_over_http_and_mcp() {
    runtime()
        .expect("create wire test runtime")
        .block_on(async {
            let dir = temp_dir("memory-recall-budget-wire-");
            let config = serde_json::from_str::<Value>(
                &json!({
                    "data_dir": dir.path(),
                    "storage_driver": "postgres",
                    "database_url": dir.database_url(),
                    "embedding_driver": "none",
                    "listen_address": "127.0.0.1"
                })
                .to_string(),
            )
            .expect("parse wire test configuration");
            let cfg = parse_config(&config, &Env::new(), "/home/test")
                .expect("validate wire test configuration");
            let live = boot(
                cfg,
                BootOpts {
                    port: Some(0),
                    quiet: true,
                    ..BootOpts::default()
                },
            )
            .await
            .expect("boot recall budget wire server");

            for budget in [
                json!(null),
                json!(true),
                json!("10"),
                json!([]),
                json!({}),
                json!(0),
                json!(-1),
                json!(1.5),
                json!(30001),
                json!(1),
                json!(30000),
                json!(1000.0),
            ] {
                let valid = budget == json!(1) || budget == json!(30000) || budget == json!(1000.0);
                for mcp in [false, true] {
                    let args = json!({
                        "prompt": "where is the cobalt deployment guide",
                        "semanticBudgetMs": budget
                    });
                    let (target, body) = if mcp {
                        (
                            "/mcp",
                            json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "tools/call",
                                "params": {"name": "recall_run", "arguments": args}
                            }),
                        )
                    } else {
                        ("/v1/recalls", args)
                    };
                    let response = request(live.port(), target, body).await;
                    if mcp {
                        assert_eq!(response.status, 200, "budget {budget}: {}", response.body);
                        let error = response.json.as_ref().and_then(|value| value.get("error"));
                        if valid {
                            assert!(error.is_none(), "budget {budget}: {}", response.body);
                            assert!(
                                mcp_result(&response).is_some(),
                                "budget {budget}: {}",
                                response.body
                            );
                        } else {
                            assert_eq!(
                                error
                                    .and_then(|value| value.get("code"))
                                    .and_then(Value::as_f64),
                                Some(-32602.0),
                                "budget {budget}: {}",
                                response.body
                            );
                            assert!(
                                response.body.contains("semanticBudgetMs"),
                                "budget {budget}: {}",
                                response.body
                            );
                        }
                    } else {
                        assert_eq!(
                            response.status,
                            if valid { 200 } else { 400 },
                            "budget {budget}: {}",
                            response.body
                        );
                        if !valid {
                            assert!(
                                response.body.contains("semanticBudgetMs"),
                                "budget {budget}: {}",
                                response.body
                            );
                        }
                    }
                }
            }
            live.stop().await;
        });
}

#[test]
#[allow(clippy::expect_used)]
fn recall_semantic_budget_reaches_embedding_over_http_and_mcp() {
    runtime().expect("create budget propagation runtime").block_on(async {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind bounded embedding fixture");
        let provider_port = listener
            .local_addr()
            .expect("embedding fixture address")
            .port();
        let delay_ms = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicU64::new(0));
        let provider = {
            let delay_ms = Arc::clone(&delay_ms);
            let calls = Arc::clone(&calls);
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let delay_ms = Arc::clone(&delay_ms);
                    let calls = Arc::clone(&calls);
                    tokio::spawn(async move {
                        let body = read_request(&mut sock).await;
                        calls.fetch_add(1, Ordering::SeqCst);
                        let req: Value = serde_json::from_slice(&body)
                            .expect("decode embedding fixture request");
                        let delay = delay_ms.load(Ordering::SeqCst);
                        if delay > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        }
                        let count = req["input"].as_array().map_or(1, Vec::len);
                        let data: Vec<Value> = (0..count)
                            .map(|index| json!({"index": index, "embedding": [1.0, 0.0]}))
                            .collect();
                        let body = json!({
                            "data": data,
                            "usage": {"prompt_tokens": 1, "total_tokens": 1}
                        })
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(response.as_bytes()).await;
                    });
                }
            })
        };
        let dir = temp_dir("memory-budget-propagation-");
        let config = serde_json::from_str::<Value>(
            &json!({
                "data_dir": dir.path(),
                "storage_driver": "postgres",
                    "database_url": dir.database_url(),
                "embedding_driver": "openai-compatible",
                "embedding_base_url": format!("http://127.0.0.1:{provider_port}/v1"),
                "embedding_api_key": "test-only",
                "embedding_model": "budget-fixture",
                "embedding_dimensions": 2,
                "embedding_timeout_ms": 10000,
                "listen_address": "127.0.0.1"
            })
            .to_string(),
        )
        .expect("parse propagation configuration");
        let cfg = parse_config(&config, &Env::new(), "/home/test")
            .expect("validate propagation configuration");
        bfm_store::registry::write_state_file(
            &dir.path().join("state").join("settings.json"),
            &json!({"agent_overrides": {"local": {"observeEvents": ["context.resolve"]}}})
                .to_string(),
        )
        .await
        .expect("limit the fixture to recall");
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
        .expect("boot propagation wire server");

        let write = request(
            live.port(),
            "/v1/memories",
            json!({
                "content": "The cobalt deployment guide is kept in the release handbook.",
                "category": "fact",
                "subject": "cobalt deployment guide"
            }),
        )
        .await;
        assert_eq!(write.status, 200, "{}", write.body);
        let id = write
            .json
            .as_ref()
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .expect("written memory id")
            .to_owned();
        for body in [
            json!({"prompt": "locate cobalt deployment guide", "semanticBudgetMs": 150}),
            json!({"prompt": "find cobalt deployment guide"}),
        ] {
            let response = request(live.port(), "/v1/recalls", body).await;
            assert_eq!(response.status, 200, "{}", response.body);
            assert_eq!(
                response
                    .json
                    .as_ref()
                    .and_then(|value| value.get("degraded"))
                    .and_then(Value::as_bool),
                Some(false),
                "{}",
                response.body
            );
        }

        delay_ms.store(500, Ordering::SeqCst);
        for mcp in [false, true] {
            let args = json!({"prompt": "cobalt deployment guide", "semanticBudgetMs": 150});
            let (target, body) = if mcp {
                (
                    "/mcp",
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "recall_run", "arguments": args}
                    }),
                )
            } else {
                ("/v1/recalls", args)
            };
            let before = calls.load(Ordering::SeqCst);
            let response = tokio::time::timeout(
                std::time::Duration::from_millis(400),
                request(live.port(), target, body),
            )
            .await
            .expect("explicit semantic budget must not await the 500ms provider");
            assert_eq!(response.status, 200, "{}", response.body);
            let result = if mcp {
                mcp_result(&response)
            } else {
                response.json.clone()
            }
            .expect("decode recall result");
            assert_eq!(result.get("degraded").and_then(Value::as_bool), Some(true), "{}", response.body);
            assert!(
                result
                    .get("includedMemories")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.iter().any(|item| {
                        item.get("id").and_then(Value::as_str) == Some(id.as_str())
                    })),
                "must retrieve the real current lexical memory: {}",
                response.body
            );
            assert_eq!(
                calls.load(Ordering::SeqCst) - before,
                1,
                "budgeted query embedding must make one attempt"
            );
        }
        delay_ms.store(6000, Ordering::SeqCst);
        let before = calls.load(Ordering::SeqCst);
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            request(
                live.aclp_addr.port(),
                "/aclp",
                json!({
                    "jsonrpc": "2.0",
                    "id": "budget-recall",
                    "method": "input.submitted",
                    "params": {
                        "sessionId": "budget-recall",
                        "content": [{"type": "text", "text": "find the cobalt deployment guide"}]
                    }
                }),
            ),
        )
        .await
        .expect("ACLP recall must finish before the caller deadline");
        assert_eq!(response.status, 200, "{}", response.body);
        assert!(
            response
                .json
                .as_ref()
                .and_then(|value| value.pointer("/result/context"))
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item["id"] == id)),
            "ACLP must inject the lexical match: {}",
            response.body
        );
        assert_eq!(calls.load(Ordering::SeqCst) - before, 1);
        live.stop().await;
        provider.abort();
    });
}
