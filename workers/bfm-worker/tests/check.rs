#![forbid(unsafe_code)]

use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use bfm_worker::check::{describe, probe};
use bfm_worker::config::{HarnessKind, InferenceProvider};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const KEY: &str = "sk-check-secret";

async fn spawn_llm(status: StatusCode, body: Value) -> InferenceProvider {
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let body = body.clone();
            async move { (status, Json(body)) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind mock llm: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("llm local_addr: {e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    InferenceProvider::OpenAi {
        base_url: format!("http://{addr}/v1"),
        model: "test-model".to_owned(),
        api_key: Some(KEY.to_owned()),
    }
}

fn answer(plan: &Value) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": plan.to_string()}}]})
}

#[tokio::test]
async fn a_model_that_extracts_the_note_is_verified() {
    let plan =
        json!({"memories": [{"content": "Standup is at 10am on Tuesdays.", "category": "fact"}]});
    let p = spawn_llm(StatusCode::OK, answer(&plan)).await;
    assert_eq!(probe(&p).await, Ok(()));
}

#[tokio::test]
async fn a_model_that_extracts_nothing_fails() {
    let p = spawn_llm(StatusCode::OK, answer(&json!({}))).await;
    let e = probe(&p).await.err().unwrap_or_default();
    assert!(e.contains("no memory or node"), "{e}");
}

#[tokio::test]
async fn a_refusal_fails_without_printing_the_key() {
    let body = json!({"error": {"message": format!("Incorrect API key provided: {KEY}")}});
    let p = spawn_llm(StatusCode::UNAUTHORIZED, body).await;
    let e = probe(&p).await.err().unwrap_or_default();
    assert!(e.contains("401"), "{e}");
    assert!(!e.contains(KEY), "{e}");
}

#[tokio::test]
async fn passthrough_needs_no_model() {
    assert_eq!(probe(&InferenceProvider::Passthrough).await, Ok(()));
}

#[test]
fn each_provider_is_described_without_its_key() {
    assert_eq!(
        describe(&InferenceProvider::Passthrough),
        "passthrough (no model; items are stored as written)"
    );
    assert_eq!(
        describe(&InferenceProvider::OpenAi {
            base_url: "http://127.0.0.1:8080/v1".to_owned(),
            model: "m1".to_owned(),
            api_key: Some(KEY.to_owned()),
        }),
        "openai-compatible at http://127.0.0.1:8080/v1, model m1"
    );
    let harness = |model: Option<&str>| InferenceProvider::Harness {
        kind: HarnessKind::OpenCode,
        model: model.map(str::to_owned),
        bin: None,
    };
    assert_eq!(describe(&harness(None)), "opencode CLI");
    assert_eq!(describe(&harness(Some("m2"))), "opencode CLI, model m2");
}
