use serde_json::{Map, Value};

use crate::core::access::{Read, Write};
use crate::core::temporal::parse_instant;
use crate::service::fault::Fault;
use crate::service::service::{EmitEventRequest, ListEventsQuery};

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn opt_str_prop(obj: &Map<String, Value>, keys: &[&str]) -> Result<Option<String>, Fail> {
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => return Ok(Some(s.clone())),
            Some(_) => return Err(Fail::range(format!("{key} must be a string"))),
        }
    }
    Ok(None)
}

fn parse_emit_request(body: &Value) -> Result<EmitEventRequest, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    let kind = opt_str_prop(obj, &["kind"])?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::range("kind must be a non-empty string"))?;

    let mut targets: Vec<String> = Vec::new();
    match obj.get("targets") {
        None | Some(Value::Null) => {}
        Some(Value::Array(arr)) => {
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(Fail::range("targets must be an array of non-empty strings"));
                };
                targets.push(s.to_owned());
            }
        }
        Some(_) => return Err(Fail::range("targets must be an array of strings")),
    }
    if let Some(target_id) = opt_str_prop(obj, &["targetId", "target_id"])? {
        let trimmed = target_id.trim();
        if !trimmed.is_empty() && !targets.iter().any(|t| t == trimmed) {
            targets.push(trimmed.to_owned());
        }
    }

    let item_id = opt_str_prop(obj, &["itemId", "item_id"])?;
    let agent = opt_str_prop(obj, &["agent"])?;
    let session_key = opt_str_prop(obj, &["sessionKey", "session_key"])?;
    let workspace = opt_str_prop(obj, &["workspace"])?;
    let payload = match obj.get("payload") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(_) => return Err(Fail::range("payload must be a JSON object")),
    };

    Ok(EmitEventRequest {
        kind,
        targets,
        item_id,
        agent,
        session_key,
        workspace,
        payload,
    })
}

fn parse_i64_min(raw: Option<&str>, name: &str, min: i64) -> Result<Option<i64>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let val = raw
        .parse::<i64>()
        .map_err(|_| Fail::range(format!("invalid {name}: {raw}")))?;
    if val < min {
        return Err(Fail::range(format!("{name} must be at least {min}")));
    }
    Ok(Some(val))
}

fn parse_since(raw: Option<&str>) -> Result<Option<f64>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    parse_instant(raw)
        .map(Some)
        .ok_or_else(|| Fail::range(format!("invalid since ISO-8601 timestamp: {raw}")))
}

fn parse_usize_range(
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

pub(super) async fn handle(b: &ServiceBackend, c: &Call<'_>) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/graphs/{graph}/events" => {
            async {
                let write = c.permit::<Write>()?;
                let req = parse_emit_request(c.body)?;
                let svc = b.graph_service(graph_name).await?;
                let resp = svc.emit_event(write, &req).await.map_err(fault)?;
                if !resp.updated_nodes.is_empty() && b.is_default_graph(graph_name).await {
                    svc.reindex(graph_name);
                }
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize emit event response: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "GET /v1/graphs/{graph}/events" => {
            async {
                let read = c.permit::<Read>()?;
                let kinds: Vec<String> = c
                    .url
                    .get("kind")
                    .map(|raw| {
                        raw.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let query = ListEventsQuery {
                    after: parse_i64_min(c.url.get("after"), "after", 0)?,
                    since: parse_since(c.url.get("since"))?,
                    kinds,
                    workspace: c
                        .url
                        .get("workspace")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    target: c
                        .url
                        .get("target")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    limit: parse_usize_range(c.url.get("limit"), "limit", 1, 200)?,
                };
                let svc = b.graph_service(graph_name).await?;
                let resp = svc.list_events(read, &query).await.map_err(fault)?;
                let val = serde_json::to_value(&resp)
                    .map_err(|e| Fail::other(format!("serialize events list response: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
