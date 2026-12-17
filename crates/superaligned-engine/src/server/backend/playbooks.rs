use std::time::Duration;

use serde_json::{Value, json};

use crate::core::access::{Read, Write};
use crate::service::fault::Fault;
use crate::service::service::{
    PlaybookDuplicatesQuery, PlaybookGuardInput, PlaybookListQuery, PlaybookReportRequest,
    ReuseQuery, StructureListQuery,
};
use crate::store::port::StorageLike;

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

fn parse_usize_param(
    raw: Option<&str>,
    name: &str,
    min: usize,
    max: usize,
) -> Result<Option<usize>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let val = raw
        .parse::<usize>()
        .map_err(|_| Fail::range(format!("invalid {name}: {raw}")))?;
    if val < min || val > max {
        return Err(Fail::range(format!(
            "{name} must be between {min} and {max}"
        )));
    }
    Ok(Some(val))
}

fn opt_str_prop(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Result<Option<String>, Fail> {
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => return Ok(Some(s.clone())),
            Some(_) => return Err(Fail::range(format!("{key} must be a string"))),
        }
    }
    Ok(None)
}

fn opt_bool_prop(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Result<Option<bool>, Fail> {
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::Bool(b)) => return Ok(Some(*b)),
            Some(_) => return Err(Fail::range(format!("{key} must be a boolean"))),
        }
    }
    Ok(None)
}

fn parse_report_request(body: &Value) -> Result<PlaybookReportRequest, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    let outcome = opt_str_prop(obj, &["outcome"])?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::range("outcome must be a non-empty string"))?;
    let agent = opt_str_prop(obj, &["agent"])?;
    let session_key = opt_str_prop(obj, &["sessionKey", "session_key"])?;
    let failed_step_id = opt_str_prop(obj, &["failedStepId", "failed_step_id"])?;
    let note = opt_str_prop(obj, &["note"])?;
    let mark_stale = opt_bool_prop(obj, &["markStale", "mark_stale"])?;
    let guard = match obj.get("guard") {
        None | Some(Value::Null) => None,
        Some(Value::Object(g)) => Some(PlaybookGuardInput {
            content: opt_str_prop(g, &["content"])?,
            recovery: opt_str_prop(g, &["recovery"])?,
        }),
        Some(_) => return Err(Fail::range("guard must be an object")),
    };
    Ok(PlaybookReportRequest {
        outcome,
        agent,
        session_key,
        failed_step_id,
        note,
        guard,
        mark_stale,
    })
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/internal/graphs/{graph}/playbooks" => {
            async {
                let read = c.permit::<Read>()?;
                let query = PlaybookListQuery {
                    workspace: c
                        .url
                        .get("workspace")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    lifecycle: c
                        .url
                        .get("lifecycle")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    q: c.url
                        .get("q")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    limit: parse_usize_param(c.url.get("limit"), "limit", 1, 200)?,
                };
                if graph_name == b.svc.graph().as_str() {
                    b.svc.drain_records(DRAIN_TIMEOUT).await;
                }
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let resp = svc.list_playbooks(read, &query).await.map_err(fault)?;
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize playbooks: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "GET /v1/internal/graphs/{graph}/playbooks/duplicates" => {
            async {
                let read = c.permit::<Read>()?;
                let threshold = match c
                    .url
                    .get("threshold")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    None => None,
                    Some(raw) => Some(
                        raw.parse::<f64>()
                            .map_err(|_| Fail::range(format!("invalid threshold: {raw}")))?,
                    ),
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let resp = svc
                    .find_playbook_duplicates(read, &PlaybookDuplicatesQuery { threshold })
                    .await
                    .map_err(fault)?;
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize playbook duplicates: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "POST /v1/internal/graphs/{graph}/playbooks/{id}/merge" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("playbook id is required"))?;
                let obj = c
                    .body
                    .as_object()
                    .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
                let dup = opt_str_prop(obj, &["duplicateId", "duplicate_id"])?
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("duplicateId must be a non-empty string"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let playbook = svc.merge_playbooks(write, id, &dup).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "ok": true,
                    "merged": dup,
                    "playbook": playbook,
                })))
            }
            .await
        }
        "POST /v1/internal/graphs/{graph}/playbooks/{id}/report" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("playbook id is required"))?;
                let req = parse_report_request(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let playbook = svc
                    .report_playbook_outcome(write, id, &req)
                    .await
                    .map_err(fault)?;
                if graph_name == b.svc.graph().as_str() {
                    b.svc.reindex(graph_name);
                }
                Ok(Out::Json(json!({
                    "ok": true,
                    "playbook": playbook,
                })))
            }
            .await
        }
        "DELETE /v1/internal/graphs/{graph}/playbooks/{id}" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("playbook id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deleted = svc.delete_playbook(write, id).await.map_err(fault)?;
                if !deleted {
                    return Err(Fail::new(404, format!("playbook {id} not found")));
                }
                Ok(Out::Json(json!({
                    "ok": true,
                    "id": id,
                })))
            }
            .await
        }
        "GET /v1/internal/graphs/{graph}/reuse" => {
            async {
                let read = c.permit::<Read>()?;
                let days = match c.url.get("days").map(str::trim).filter(|s| !s.is_empty()) {
                    None => None,
                    Some(raw) => {
                        let parsed = raw
                            .parse::<usize>()
                            .map_err(|_| Fail::range(format!("invalid days: {raw}")))?;
                        Some(parsed.clamp(1, 90))
                    }
                };
                let limit = match c.url.get("limit").map(str::trim).filter(|s| !s.is_empty()) {
                    None => None,
                    Some(raw) => {
                        let parsed = raw
                            .parse::<usize>()
                            .map_err(|_| Fail::range(format!("invalid limit: {raw}")))?;
                        Some(parsed.clamp(1, 100))
                    }
                };
                let query = ReuseQuery {
                    days,
                    workspace: c
                        .url
                        .get("workspace")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    limit,
                };
                if graph_name == b.svc.graph().as_str() {
                    b.svc.drain_records(DRAIN_TIMEOUT).await;
                }
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let resp = svc.query_reuse_metrics(read, &query).await.map_err(fault)?;
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize reuse metrics: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "GET /v1/internal/graphs/{graph}/structures" => {
            async {
                let read = c.permit::<Read>()?;
                let query = StructureListQuery {
                    channel: c
                        .url
                        .get("channel")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    workspace: c
                        .url
                        .get("workspace")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    q: c.url
                        .get("q")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    limit: parse_usize_param(c.url.get("limit"), "limit", 1, 200)?,
                };
                if graph_name == b.svc.graph().as_str() {
                    b.svc.drain_records(DRAIN_TIMEOUT).await;
                }
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let resp = svc.list_structures(read, &query).await.map_err(fault)?;
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize structures: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
