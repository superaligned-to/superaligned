use bfm_core::json::obj;
use bfm_service::service::OBSERVE_EVENTS;
use serde_json::{Map, Value};

use super::dispatch::Args;
use super::{Ctx, McpBackend, McpError, McpResult, RouteCall};

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn body_from(a: &Args<'_>, keys: &[&str]) -> Value {
    let mut map = Map::new();
    for &k in keys {
        if let Some(v) = a.raw(k) {
            map.insert(k.to_owned(), v.clone());
        }
    }
    Value::Object(map)
}

pub(super) fn validate_semantic_budget(value: Option<&Value>) -> Result<(), McpError> {
    if let Some(value) = value {
        let valid = value
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (1.0..=30000.0).contains(&n));
        if !valid {
            return Err(McpError::bad_request(
                "semanticBudgetMs must be an integer from 1 to 30000",
            ));
        }
    }
    Ok(())
}

fn harness_event(a: &Args<'_>) -> Result<Option<String>, McpError> {
    match a.raw("harnessEvent") {
        None => Ok(None),
        Some(Value::String(ev)) if OBSERVE_EVENTS.contains(&ev.as_str()) => Ok(Some(ev.clone())),
        Some(_) => Err(McpError::bad_request(format!(
            "harnessEvent must be one of {}",
            OBSERVE_EVENTS.join(", ")
        ))),
    }
}

pub(super) async fn run_legacy<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    a: &Args<'_>,
) -> Option<McpResult> {
    let res = match name {
        "recall_diagnose" => {
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls/diagnoses",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body: body_from(a, &["prompt"]),
                    },
                )
                .await
        }
        "document_import" => {
            if let Some(raw_job) = a.raw("jobId").filter(|v| !v.is_null()) {
                match raw_job.as_str().filter(|s| !s.is_empty()) {
                    Some(job) => {
                        backend
                            .route(
                                principal,
                                &RouteCall {
                                    key: "GET /v1/imports/{id}",
                                    graph: None,
                                    id: Some(job),
                                    query: Vec::new(),
                                    body: obj(vec![]),
                                },
                            )
                            .await
                    }
                    None => Err(McpError::bad_request("jobId must be a non-empty string")),
                }
            } else {
                backend
                    .route(
                        principal,
                        &RouteCall {
                            key: "POST /v1/imports",
                            graph: None,
                            id: None,
                            query: Vec::new(),
                            body: body_from(a, &["slug", "text", "title", "maxChunks"]),
                        },
                    )
                    .await
            }
        }
        "turn_observe" => match a.s("role").as_deref() {
            Some("user" | "assistant") => {
                if let Err(err) = harness_event(a) {
                    return Some(Err(err));
                }
                backend
                    .route(
                        principal,
                        &RouteCall {
                            key: "POST /v1/turns",
                            graph: None,
                            id: None,
                            query: Vec::new(),
                            body: body_from(
                                a,
                                &[
                                    "sessionKey",
                                    "role",
                                    "content",
                                    "flush",
                                    "observedAt",
                                    "turnId",
                                    "workspace",
                                ],
                            ),
                        },
                    )
                    .await
            }
            _ => Err(McpError::bad_request(
                "role must be \"user\" or \"assistant\"",
            )),
        },
        "recall_run" => {
            if let Err(err) = validate_semantic_budget(a.raw("semanticBudgetMs")) {
                return Some(Err(err));
            }
            let event = match harness_event(a) {
                Ok(event) => event,
                Err(err) => return Some(Err(err)),
            };
            let mut body = body_from(
                a,
                &[
                    "prompt",
                    "sessionKey",
                    "semanticBudgetMs",
                    "asOf",
                    "limit",
                    "withMemories",
                    "workspace",
                    "includeSource",
                ],
            );
            if event.as_deref() == Some("context.resolve")
                && let Some(map) = body.as_object_mut()
            {
                map.insert("surface".to_owned(), text("hook"));
            }
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body,
                    },
                )
                .await
        }
        "recall_feedback" => {
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/recalls/feedback",
                        graph: None,
                        id: None,
                        query: Vec::new(),
                        body: body_from(a, &["memoryIds", "verdict", "sessionKey"]),
                    },
                )
                .await
        }
        _ => return None,
    };
    Some(res)
}
