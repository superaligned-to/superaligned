//! The LLM-client golden lane.
//!
//! `fixtures/ingest/llm-cases.json` is recorded from the reference
//! implementation. This lane replays it:
//!
//! - `extractJson` accept/refuse cases;
//! - the OpenAI transport's pure halves (URL join, headers, content/usage
//!   readers, `describeFailure`);
//! - the OpenAI request over a real socket: a local stub server records what
//!   the transport sent (path, method, headers, body) and the recorded
//!   request/response pair must match.

use std::sync::{Arc, Mutex};

use bfm_service::http::describe_failure;
use bfm_worker::llm::openai::{
    OpenAiTransport, build_headers, chat_completions_url, read_content, read_usage,
};
use bfm_worker::llm::{
    ChatMessage, ChatRole, CompletionUsage, Transport, TransportRequest, extract_json,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/llm-cases.json");

fn fixture() -> Value {
    serde_json::from_str::<Value>(FIXTURE)
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn opt_number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn role_of(text: &str) -> ChatRole {
    match text {
        "system" => ChatRole::System,
        "user" => ChatRole::User,
        "assistant" => ChatRole::Assistant,
        other => panic!("unknown role {other}"),
    }
}

#[test]
fn the_recorded_extract_json_cases_replay() {
    for case in array(&fixture(), "extractJson") {
        let input = text(case, "input");
        let result = extract_json(input);
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(result.is_ok(), recorded_ok, "{input}");
        if recorded_ok {
            let value = result.unwrap_or_else(|error| panic!("{input}: {error}"));
            assert_eq!(
                value.to_string(),
                field(case, "value").to_string(),
                "{input}"
            );
        } else {
            let error = result.err().unwrap_or_else(|| panic!("{input}: accepted"));
            assert_eq!(error.message, text(case, "message"), "{input}");
        }
    }
}

#[test]
fn the_recorded_openai_pure_cases_replay() {
    let fixture = fixture();
    let openai = field(&fixture, "openai");
    for case in array(openai, "urls") {
        let base = text(case, "baseUrl");
        let result = chat_completions_url(base);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{base}"
        );
        if let Ok(url) = result {
            assert_eq!(url, text(case, "url"), "{base}");
        }
    }
    for case in array(openai, "headers") {
        let key = field(case, "apiKey").as_str();
        let recorded = field(case, "headers");
        let expected: Vec<(String, String)> = recorded
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_owned()))
            .collect();
        let mut actual = build_headers(key);
        actual.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(actual, expected, "{:?}", key);
    }
    for case in array(openai, "contents") {
        let name = text(case, "name");
        let payload = field(case, "payload");
        let result = read_content(payload);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{name}"
        );
        match result {
            Ok(content) => assert_eq!(content, text(case, "content"), "{name}"),
            Err(error) => assert_eq!(error.message, text(case, "message"), "{name}"),
        }
    }
    for case in array(openai, "usage") {
        let name = text(case, "name");
        let usage = read_usage(field(case, "payload"));
        let recorded = field(case, "usage");
        let expected = match recorded {
            Value::Null => None,
            other => Some(CompletionUsage {
                input_tokens: opt_number(other, "inputTokens"),
                output_tokens: opt_number(other, "outputTokens"),
            }),
        };
        assert_eq!(usage, expected, "{name}");
    }
    for case in array(openai, "failures") {
        let message = describe_failure(
            field(case, "status").as_f64().unwrap_or(0.0) as u16,
            text(case, "body"),
        );
        assert_eq!(message, text(case, "message"), "{}", text(case, "name"));
    }
}

#[tokio::test]
async fn the_recorded_openai_requests_go_out_over_a_real_socket() {
    // `reqwest` is built with `rustls-no-provider`; the workspace's `ring`
    // provider has to be installed as the process default once. The bench
    // runner exposes exactly that step, so the lane reuses it rather than
    // growing a new dev-dependency edge.
    bfm_tests::install_crypto_provider();
    let fixture = fixture();
    for case in array(field(&fixture, "openai"), "requests") {
        let name = text(case, "name");
        let recorded_sent = field(case, "sent");
        let recorded_url = text(recorded_sent, "url");
        let recorded_path = {
            // The path half of the recorded url, without pulling a URL crate
            // into the lane: after "scheme://host" the first "/" starts it.
            let after_scheme = recorded_url.split_once("://").map(|(_, rest)| rest);
            after_scheme
                .and_then(|rest| rest.find('/').map(|at| rest[at..].to_owned()))
                .unwrap_or_else(|| "/".to_owned())
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let address = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let captured = Arc::new(Mutex::new(None::<String>));
        let captured_for_task = Arc::clone(&captured);
        let answer = r#"{"choices":[{"message":{"content":"the answer"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = vec![0u8; 8192];
                let mut request = String::new();
                loop {
                    match socket.read(&mut buffer).await {
                        Ok(0) => break,
                        Ok(read) => {
                            request.push_str(&String::from_utf8_lossy(&buffer[..read]));
                            if request.contains("\r\n\r\n") {
                                let header_end = request.find("\r\n\r\n").unwrap_or(0) + 4;
                                let head = &request[..header_end];
                                let length = head
                                    .lines()
                                    .find_map(|line| {
                                        let lower = line.to_lowercase();
                                        lower
                                            .strip_prefix("content-length:")
                                            .map(|rest| rest.trim().parse::<usize>().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if request.len() >= header_end + length {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Ok(mut slot) = captured_for_task.lock() {
                    *slot = Some(request.clone());
                }
                let body = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        // The recorded bases carry a `/v1` prefix; serve the stub under the
        // same path so the request line is comparable.
        let base_url = format!("http://{address}/v1");
        let transport =
            OpenAiTransport::connect(&base_url, field(case, "apiKey").as_str().map(str::to_owned))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        let request = field(case, "request");
        let messages: Vec<ChatMessage> = array(request, "messages")
            .iter()
            .map(|message| ChatMessage {
                role: role_of(text(message, "role")),
                content: text(message, "content").to_owned(),
            })
            .collect();
        let result = transport
            .complete(TransportRequest {
                model: text(request, "model").to_owned(),
                job: None,
                messages,
                timeout_ms: field(request, "timeoutMs")
                    .as_f64()
                    .unwrap_or_else(|| panic!("{name}: timeout"))
                    as u64,
                signal: None,
            })
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));

        // The response half: the recorded result, read through the same
        // readers the transport uses.
        let recorded_result = field(case, "result");
        assert_eq!(result.content, text(recorded_result, "content"), "{name}");
        assert_eq!(
            result.usage.as_ref().and_then(|usage| usage.input_tokens),
            opt_number(field(recorded_result, "usage"), "inputTokens"),
            "{name}: input tokens"
        );

        // The request half: the recorded path, method, headers and body.
        assert_eq!(
            transport.url(),
            format!("{base_url}/chat/completions"),
            "{name}: url join"
        );
        let captured = captured
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_else(|| panic!("{name}: no request captured"));
        let request_line = captured.lines().next().unwrap_or_default();
        assert_eq!(
            request_line,
            format!("POST {recorded_path} HTTP/1.1"),
            "{name}"
        );
        let recorded_headers = field(recorded_sent, "headers");
        for (header, value) in recorded_headers.as_object().into_iter().flatten() {
            let expected = format!(
                "{header}: {value}",
                value = value.as_str().unwrap_or_default()
            );
            let found = captured
                .lines()
                .any(|line| line.to_lowercase() == expected.to_lowercase());
            assert!(found, "{name}: header {expected} not sent");
        }
        let body_start = captured.find("\r\n\r\n").unwrap_or(0) + 4;
        let body = serde_json::from_str::<Value>(captured[body_start..].trim())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            body.to_string(),
            field(recorded_sent, "body").to_string(),
            "{name}: body"
        );
    }
}
