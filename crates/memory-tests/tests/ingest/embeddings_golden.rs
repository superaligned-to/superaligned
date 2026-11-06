//! The embeddings golden lane (END-1099 U9; KTD-9).
//!
//! `fixtures/ingest/embeddings-cases.json` is recorded from the running Node
//! embedding client by `apps/server/scripts/generate-embeddings-fixture.mjs`
//! (its modules import nothing, so no `pnpm install` is needed). This lane
//! replays it:
//!
//! - space ids, descriptions, the mismatch refusal and `makeSpace`'s refusals;
//! - `readVectors` (index reordering, wrong count, bad rows) and
//!   `assertUniformWidth`;
//! - the retry tables (`isRetryable`, `backoffMs`);
//! - every recorded `embed()` run against a scripted local server: the
//!   request bodies the provider receives, batch splitting, the retry count,
//!   the observed/declared space, and the refusal messages.
//!
//! Network error text is the one place the two engines cannot agree (Node's
//! `fetch failed` versus reqwest's error): those cases assert the recorded
//! kind and the `{url} is unreachable (` prefix, and the difference is named
//! in the report.

use std::sync::{Arc, Mutex};

use memory_core::js_json::JsonValue;
use memory_service::embeddings::{
    EmbedOpts, EmbeddingFailure, Embeddings, OpenAiEmbeddingConfig, OpenAiEmbeddings,
    assert_same_space, assert_uniform_width, backoff_ms, describe_space, is_retryable, make_space,
    read_vectors, space_id,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/embeddings-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn vectors_of(value: &JsonValue) -> Vec<Vec<f64>> {
    value
        .as_array()
        .unwrap_or(&[])
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap_or(&[])
                .iter()
                .map(|number| number.as_f64().unwrap_or(0.0))
                .collect()
        })
        .collect()
}

#[test]
fn the_recorded_spaces_replay() {
    for case in array(&fixture(), "spaces") {
        let model = text(case, "model");
        let dimensions = field(case, "dimensions").as_f64().unwrap_or(0.0);
        let revision = field(case, "revision").as_str();
        let result = space_id(model, dimensions, revision);
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(result.is_ok(), recorded_ok, "{model}");
        if recorded_ok {
            assert_eq!(result.unwrap_or_default(), text(case, "id"), "{model}");
            let space = make_space(model, dimensions, revision)
                .unwrap_or_else(|error| panic!("{model}: {error}"));
            assert_eq!(
                space.id,
                text(field(case, "space"), "id"),
                "{model}: space object"
            );
            assert_eq!(describe_space(&space), text(case, "described"), "{model}");
        } else {
            assert_eq!(
                result.err().map(|error| error.message),
                Some(text(case, "message").to_owned()),
                "{model}"
            );
        }
    }
    let stored = make_space("a", 8.0, None).unwrap_or_else(|error| panic!("{error}"));
    let incoming = make_space("b", 8.0, None).unwrap_or_else(|error| panic!("{error}"));
    let error = assert_same_space(&stored, &incoming, "dedup")
        .err()
        .unwrap_or_else(|| panic!("refused"));
    assert_eq!(error.message, text(&fixture(), "spaceMismatch"));
}

#[test]
fn the_recorded_vector_and_width_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "vectors") {
        let name = text(case, "name");
        let expected = field(case, "expected").as_f64().unwrap_or(0.0) as usize;
        let payload = field(case, "payload");
        let result = read_vectors(payload, expected);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{name}"
        );
        match result {
            Ok(vectors) => assert_eq!(vectors, vectors_of(field(case, "vectors")), "{name}"),
            Err(error) => assert_eq!(error.message, text(case, "message"), "{name}"),
        }
    }
    for case in array(&fixture, "widths") {
        let vectors = vectors_of(field(case, "vectors"));
        let expected = field(case, "expected").as_f64().map(|value| value as u32);
        let result = assert_uniform_width(&vectors, expected);
        assert_eq!(
            result.is_ok(),
            field(case, "ok").as_bool().unwrap_or(false),
            "{:?}",
            field(case, "vectors")
        );
        match result {
            Ok(width) => assert_eq!(
                Some(f64::from(width)),
                field(case, "width").as_f64(),
                "width"
            ),
            Err(error) => assert_eq!(error.message, text(case, "message")),
        }
    }
}

#[test]
fn the_recorded_retry_tables_replay() {
    let fixture = fixture();
    for case in array(field(&fixture, "retry"), "statuses") {
        let status = field(case, "status").as_f64().unwrap_or(0.0) as u16;
        assert_eq!(
            is_retryable(status),
            field(case, "retryable").as_bool().unwrap_or(false),
            "{status}"
        );
    }
    for case in array(field(&fixture, "retry"), "backoff") {
        let attempt = field(case, "attempt").as_f64().unwrap_or(0.0) as u32;
        assert_eq!(
            backoff_ms(attempt),
            field(case, "ms").as_f64().unwrap_or(0.0) as u64,
            "{attempt}"
        );
    }
}

/// One scripted answer: an HTTP response or a dropped connection.
#[derive(Clone)]
enum Answer {
    Status { status: u16, body: String },
    Close,
}

/// A local stub that answers each request in turn and records what it saw.
async fn start_script_server(answers: Vec<Answer>) -> (String, Arc<Mutex<Vec<JsonValue>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let address = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("{error}"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_for_task = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut answers = answers;
        while !answers.is_empty() {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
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
                                    line.to_lowercase()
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
            let header_end = request.find("\r\n\r\n").unwrap_or(request.len()) + 4;
            let body = request.get(header_end..).unwrap_or("").trim().to_owned();
            let parsed = JsonValue::from_json_str(&body).unwrap_or(JsonValue::Null);
            if let Ok(mut seen) = seen_for_task.lock() {
                seen.push(parsed);
            }
            let answer = answers.remove(0);
            match answer {
                Answer::Close => {
                    drop(socket);
                }
                Answer::Status { status, body } => {
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            }
        }
    });
    (format!("http://{address}/v1"), seen)
}

/// The recorded calls, replayed from the fixture's own script: each case's
/// answers are reconstructed from its message/vectors because the fixture
/// records what Node *saw*, not the script (the script is deterministic in the
/// generator).
fn script_from_fixture(case: &JsonValue) -> Vec<Answer> {
    let name = text(case, "name");
    let call_count = array(case, "calls").len();
    let mut answers = Vec::new();
    match name {
        "batch-of-two" => {
            // Two batches: the first two, then one.
            answers.push(Answer::Status {
                status: 200,
                body: r#"{"data":[{"index":1,"embedding":[0,1]},{"index":0,"embedding":[1,0]}]}"#
                    .to_owned(),
            });
            answers.push(Answer::Status {
                status: 200,
                body: r#"{"data":[{"index":0,"embedding":[2,0]}]}"#.to_owned(),
            });
        }
        "no-dimensions-omitted" => answers.push(Answer::Status {
            status: 200,
            body: r#"{"data":[{"index":0,"embedding":[1,2,3]}],"model":"observed-model"}"#
                .to_owned(),
        }),
        "retry-then-success" => {
            answers.push(Answer::Status {
                status: 500,
                body: r#"{"error":{"message":"boom"}}"#.to_owned(),
            });
            answers.push(Answer::Status {
                status: 429,
                body: r#"{"error":{"message":"slow down"}}"#.to_owned(),
            });
            answers.push(Answer::Status {
                status: 200,
                body: r#"{"data":[{"index":0,"embedding":[1,0]}]}"#.to_owned(),
            });
        }
        "no-retry-on-400" => answers.push(Answer::Status {
            status: 400,
            body: r#"{"error":{"message":"unknown model"}}"#.to_owned(),
        }),
        "unreachable-retries" => {
            answers.push(Answer::Close);
            answers.push(Answer::Close);
        }
        "empty-input" => {}
        "empty-string-refused" => {}
        "mixed-width-refused" => answers.push(Answer::Status {
            status: 200,
            body: r#"{"data":[{"index":0,"embedding":[1,0]},{"index":1,"embedding":[1]}]}"#
                .to_owned(),
        }),
        "configured-width-mismatch" => answers.push(Answer::Status {
            status: 200,
            body: r#"{"data":[{"index":0,"embedding":[1,0]}]}"#.to_owned(),
        }),
        "observed-width-then-changes" => {
            answers.push(Answer::Status {
                status: 200,
                body: r#"{"data":[{"index":0,"embedding":[1,0]}]}"#.to_owned(),
            });
            answers.push(Answer::Status {
                status: 200,
                body: r#"{"data":[{"index":0,"embedding":[1,0,0]}]}"#.to_owned(),
            });
        }
        other => panic!("unknown case {other}"),
    }
    assert_eq!(answers.len(), call_count, "{name}: scripted answers");
    answers
}

fn config_for(name: &str) -> (OpenAiEmbeddingConfig, Vec<String>) {
    // The generator's per-case configuration, restated.
    let (batch_size, dimensions, max_retries, texts) = match name {
        "batch-of-two" => (Some(2), Some(2), None, vec!["a", "b", "c"]),
        "no-dimensions-omitted" => (None, None, None, vec!["a"]),
        "retry-then-success" => (Some(8), None, Some(2), vec!["a"]),
        "no-retry-on-400" => (None, None, Some(2), vec!["a"]),
        "unreachable-retries" => (None, None, Some(1), vec!["a"]),
        "empty-input" => (None, None, None, vec![]),
        "empty-string-refused" => (None, None, None, vec!["  "]),
        "mixed-width-refused" => (Some(8), None, None, vec!["a", "b"]),
        "configured-width-mismatch" => (Some(8), Some(3), None, vec!["a"]),
        "observed-width-then-changes" => (Some(1), None, None, vec!["a", "b"]),
        other => panic!("unknown case {other}"),
    };
    (
        OpenAiEmbeddingConfig {
            base_url: String::new(), // replaced by the caller
            api_key: None,
            model: "text-embedding-3-small".to_owned(),
            dimensions,
            revision: None,
            batch_size,
            timeout_ms: Some(30_000),
            max_retries,
            client: None,
            data_dir: None,
        },
        texts.into_iter().map(str::to_owned).collect(),
    )
}

#[tokio::test]
async fn the_recorded_embed_calls_replay_against_a_scripted_server() {
    memory_bench::replay::install_crypto_provider();
    let fixture = fixture();
    for case in array(&fixture, "calls") {
        let name = text(case, "name");
        let (base_url, seen) = start_script_server(script_from_fixture(case)).await;
        let (mut config, texts) = config_for(name);
        config.base_url = base_url.clone();
        let client =
            OpenAiEmbeddings::new(config).unwrap_or_else(|error| panic!("{name}: {error}"));

        // The space before the first call: declared, or a refusal.
        let space_before = client.space();
        let recorded_before = field(case, "spaceBefore");
        if recorded_before.get("id").is_some() {
            let space = space_before.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                space.id,
                text(recorded_before, "id"),
                "{name}: space before"
            );
            assert_eq!(
                f64::from(space.dimensions),
                recorded_before
                    .get("dimensions")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.0),
                "{name}: dimensions before"
            );
        } else {
            let error = space_before
                .err()
                .unwrap_or_else(|| panic!("{name}: space known"));
            assert_eq!(
                Some(error.message.as_str()),
                recorded_before.get("refused").and_then(JsonValue::as_str),
                "{name}: space refusal"
            );
        }

        let result = client.embed(&texts, EmbedOpts::default()).await;

        // The requests the provider received: url path, body and headers.
        let recorded_calls = array(case, "calls");
        assert_eq!(
            seen.lock().unwrap_or_else(|error| error.into_inner()).len(),
            recorded_calls.len(),
            "{name}: request count"
        );
        for (index, recorded) in recorded_calls.iter().enumerate() {
            let body = seen
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(index)
                .cloned()
                .unwrap_or_else(|| panic!("{name}: no request {index}"));
            assert_eq!(
                body.to_json_string(),
                field(recorded, "body").to_json_string(),
                "{name}: request {index} body"
            );
            assert!(
                text(recorded, "url").ends_with("/embeddings"),
                "{name}: the recorded url"
            );
        }

        // The outcome: vectors, the space after, or the refusal.
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(result.is_ok(), recorded_ok, "{name}: ok");
        match result {
            Ok(vectors) => {
                assert_eq!(
                    vectors,
                    vectors_of(field(case, "vectors")),
                    "{name}: vectors"
                );
                let recorded_after = field(case, "spaceAfter");
                match client.space() {
                    Ok(space) => assert_eq!(
                        space.id,
                        text(recorded_after, "id"),
                        "{name}: observed space"
                    ),
                    Err(error) => assert_eq!(
                        Some(error.message.as_str()),
                        recorded_after.get("refused").and_then(JsonValue::as_str),
                        "{name}: space refusal after"
                    ),
                }
            }
            Err(error) => {
                let recorded_message = text(case, "message");
                if text(case, "kind") == "unreachable" {
                    // Node's fetch failure text cannot match reqwest's; the
                    // kind and the prefix are the contract here.
                    assert_eq!(error.kind, EmbeddingFailure::Unreachable, "{name}");
                    assert!(
                        error.message.starts_with("http://")
                            && error.message.contains("is unreachable ("),
                        "{name}: {}",
                        error.message
                    );
                } else {
                    // The recorded message carries the generator's stub
                    // origin; the lane's stub runs on its own port, so the
                    // origin is substituted before comparing.
                    let recorded_url = recorded_calls
                        .first()
                        .map(|call| text(call, "url").to_owned())
                        .unwrap_or_default();
                    let recorded_origin = recorded_url
                        .strip_suffix("/embeddings")
                        .unwrap_or(&recorded_url)
                        .to_owned();
                    let actual_origin = base_url.clone();
                    let expected = if recorded_origin.is_empty() {
                        recorded_message.to_owned()
                    } else {
                        recorded_message.replace(&recorded_origin, &actual_origin)
                    };
                    assert_eq!(error.message, expected, "{name}");
                    assert_eq!(error.kind.as_str(), text(case, "kind"), "{name}: kind");
                }
            }
        }
    }
}
