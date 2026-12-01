use std::future::Future;
use std::time::Duration;

use crate::core::access::Read;
use crate::core::search::nodes::parse_where;
use crate::service::fault::Fault;
use crate::service::service::{HybridQuery, NodeQuery, NodeView, Probe, Ranked, Ranking};
use crate::store::port::StorageLike;
use serde_json::{Map, Value, json};

use super::graphs::{node_json, opt_str, parse_as_of_param, parse_vector, req_str};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

/// Largest page any search or query call returns.
const MAX_RESULTS: usize = 1000;
/// The time one search or query call may take unless it asks for less.
const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// The time one search or query call may ask for.
const MAX_TIMEOUT_MS: u64 = 30_000;

struct Window {
    view: NodeView,
    limit: usize,
    timeout: Duration,
}

fn body_object<'a>(c: &'a Call<'_>) -> Result<&'a Map<String, Value>, Fail> {
    c.body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))
}

fn body_uint(
    obj: &Map<String, Value>,
    field: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| Fail::range(format!("{field} must be an integer")))?;
            if n < min || n > max {
                return Err(Fail::range(format!(
                    "{field} must be between {min} and {max}"
                )));
            }
            Ok(n)
        }
    }
}

fn parse_window(obj: &Map<String, Value>, default_limit: usize) -> Result<Window, Fail> {
    let revision = match obj.get("revision") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .filter(|r| *r >= 0)
                .ok_or_else(|| Fail::range("revision must be a non-negative integer"))?,
        ),
    };
    let as_of_raw = opt_str(obj, "as_of")?;
    if let Some(raw) = as_of_raw.as_deref()
        && raw.trim().is_empty()
    {
        return Err(Fail::range(
            "as_of must be a non-empty ISO-8601 timestamp string",
        ));
    }
    let as_of_ms = parse_as_of_param(as_of_raw.as_deref())?;
    let limit = body_uint(obj, "limit", default_limit as u64, 1, MAX_RESULTS as u64)?;
    let timeout = body_uint(obj, "timeout_ms", DEFAULT_TIMEOUT_MS, 1, MAX_TIMEOUT_MS)?;
    Ok(Window {
        view: NodeView { revision, as_of_ms },
        limit: usize::try_from(limit).unwrap_or(MAX_RESULTS),
        timeout: Duration::from_millis(timeout),
    })
}

fn req_text(obj: &Map<String, Value>) -> Result<&str, Fail> {
    req_str(obj, "text", "search")
}

/// The vector a caller supplied, with the space it lives in, or `None` when
/// the body carries neither.
fn supplied_probe(obj: &Map<String, Value>) -> Result<Option<(&str, Vec<f64>)>, Fail> {
    let has_vector = obj.get("vector").is_some_and(|v| !v.is_null());
    let space = match obj.get("space") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim()),
        Some(_) => return Err(Fail::range("space must be a non-empty string")),
    };
    match (has_vector, space) {
        (false, None) => Ok(None),
        (true, Some(space)) => {
            let vector = parse_vector(obj.get("vector"), "vector")?;
            Ok(Some((space, vector)))
        }
        (true, None) => Err(Fail::range(
            "a supplied vector needs the space it belongs to",
        )),
        (false, Some(_)) => Err(Fail::range("space needs a vector")),
    }
}

fn parse_weights(obj: &Map<String, Value>) -> Result<(f64, f64), Fail> {
    let Some(raw) = obj.get("weights").filter(|v| !v.is_null()) else {
        return Ok((1.0, 1.0));
    };
    let map = raw
        .as_object()
        .ok_or_else(|| Fail::range("weights must be an object"))?;
    for key in map.keys() {
        if key != "lexical" && key != "vector" {
            return Err(Fail::range(format!("unknown weights field: {key}")));
        }
    }
    let read_weight = |field: &str, default: f64| -> Result<f64, Fail> {
        match map.get(field) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => v
                .as_f64()
                .filter(|w| w.is_finite() && *w >= 0.0)
                .ok_or_else(|| {
                    Fail::range(format!("weights.{field} must be a non-negative number"))
                }),
        }
    };
    Ok((read_weight("lexical", 1.0)?, read_weight("vector", 1.0)?))
}

fn parse_query(obj: &Map<String, Value>, limit: usize) -> Result<NodeQuery, Fail> {
    let kind = match obj.get("type") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Some(_) => return Err(Fail::range("type must be a non-empty string")),
    };
    let conditions = match obj.get("where") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(filter)) => parse_where(filter).map_err(Fail::range)?,
        Some(_) => return Err(Fail::range("where must be an object")),
    };
    let order = match obj.get("order") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.trim() {
            "asc" => Some(false),
            "desc" => Some(true),
            other => {
                return Err(Fail::range(format!(
                    "order must be \"asc\" or \"desc\", got {other:?}"
                )));
            }
        },
        Some(_) => return Err(Fail::range("order must be \"asc\" or \"desc\"")),
    };
    let order_by = match obj.get("order_by") {
        None | Some(Value::Null) => {
            if order.is_some() {
                return Err(Fail::range("order requires order_by"));
            }
            None
        }
        Some(Value::String(path)) if !path.trim().is_empty() => {
            Some((path.trim().to_owned(), order.unwrap_or(false)))
        }
        Some(_) => return Err(Fail::range("order_by must be a non-empty property name")),
    };
    Ok(NodeQuery {
        kind,
        conditions,
        order_by,
        limit,
    })
}

fn hit_json(hit: &Ranked) -> Value {
    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(hit.node.id.clone()));
    out.insert("type".to_owned(), Value::String(hit.node.kind.clone()));
    out.insert("score".to_owned(), json!(hit.score));
    if let Some(rank) = hit.lexical_rank {
        out.insert("lexical_rank".to_owned(), json!(rank));
    }
    if let Some(rank) = hit.vector_rank {
        out.insert("vector_rank".to_owned(), json!(rank));
    }
    out.insert("node".to_owned(), node_json(&hit.node));
    Value::Object(out)
}

fn ranking_json(graph: &str, revision: i64, ranking: &Ranking) -> Value {
    let mut out = Map::new();
    out.insert("graph".to_owned(), json!(graph));
    out.insert("revision".to_owned(), json!(revision));
    if let Some(space) = &ranking.space {
        out.insert("space".to_owned(), json!(space));
    }
    out.insert(
        "hits".to_owned(),
        Value::Array(ranking.hits.iter().map(hit_json).collect()),
    );
    out.insert(
        "degraded".to_owned(),
        json!(ranking.degraded_reason.is_some()),
    );
    if let Some(reason) = &ranking.degraded_reason {
        out.insert("degraded_reason".to_owned(), json!(reason));
    }
    Value::Object(out)
}

async fn current_revision<S: StorageLike + 'static>(
    svc: &crate::service::service::MemoryService<S>,
    view: NodeView,
) -> Result<i64, Fail> {
    if let Some(rev) = view.revision {
        return Ok(rev);
    }
    Ok(svc
        .storage()
        .graph_revision()
        .await
        .map_err(|e| fail_of(&Fault::from(e)))?
        .unwrap_or(0))
}

fn timeout_fail(window: &Window) -> Fail {
    Fail::new(
        504,
        format!(
            "the call exceeded timeout_ms ({} ms)",
            window.timeout.as_millis()
        ),
    )
}

async fn timed<T>(
    window: &Window,
    deadline: tokio::time::Instant,
    work: impl Future<Output = Result<T, Fail>>,
) -> Result<T, Fail> {
    match tokio::time::timeout_at(deadline, work).await {
        Ok(res) => {
            if res.is_err() && tokio::time::Instant::now() >= deadline {
                return Err(timeout_fail(window));
            }
            res
        }
        Err(_) => Err(timeout_fail(window)),
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/graphs/{graph}/vectors/search" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 10)?;
                let text = match obj.get("text") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Some(_) => return Err(Fail::range("text must be a non-empty string")),
                };
                let supplied = supplied_probe(obj)?;
                let probe = match (text.as_deref(), supplied.as_ref()) {
                    (Some(_), Some(_)) => {
                        return Err(Fail::range(
                            "send either text or vector with space, not both",
                        ));
                    }
                    (Some(text), None) => Probe::Text(text),
                    (None, Some((space, vector))) => Probe::Embedding { space, vector },
                    (None, None) => {
                        return Err(Fail::range("send text, or a vector with its space"));
                    }
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (ranking, revision) = timed(&window, deadline, async {
                    let ranking = svc
                        .search_vector(read, window.view, probe, window.limit, deadline)
                        .await
                        .map_err(fault)?;
                    let revision = current_revision(&svc, window.view).await?;
                    Ok((ranking, revision))
                })
                .await?;
                Ok(Out::Json(ranking_json(graph_name, revision, &ranking)))
            }
            .await
        }
        "POST /v1/graphs/{graph}/search/lexical" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 10)?;
                let text = req_text(obj)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (ranking, revision) = timed(&window, deadline, async {
                    let ranking = svc
                        .search_lexical(read, window.view, text, window.limit, Some(deadline))
                        .await
                        .map_err(fault)?;
                    let revision = current_revision(&svc, window.view).await?;
                    Ok((ranking, revision))
                })
                .await?;
                Ok(Out::Json(ranking_json(graph_name, revision, &ranking)))
            }
            .await
        }
        "POST /v1/graphs/{graph}/search/hybrid" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 10)?;
                let text = req_text(obj)?;
                let supplied = supplied_probe(obj)?;
                let probe = match supplied.as_ref() {
                    Some((space, vector)) => Probe::Embedding { space, vector },
                    None => Probe::Text(text),
                };
                let (lexical_weight, vector_weight) = parse_weights(obj)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let query = HybridQuery {
                    text,
                    probe,
                    lexical_weight,
                    vector_weight,
                };
                let (ranking, revision) = timed(&window, deadline, async {
                    let ranking = svc
                        .search_hybrid(read, window.view, query, window.limit, deadline)
                        .await
                        .map_err(fault)?;
                    let revision = current_revision(&svc, window.view).await?;
                    Ok((ranking, revision))
                })
                .await?;
                Ok(Out::Json(ranking_json(graph_name, revision, &ranking)))
            }
            .await
        }
        "POST /v1/graphs/{graph}/query" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 100)?;
                let query = parse_query(obj, window.limit)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (outcome, revision) = timed(&window, deadline, async {
                    let outcome = svc
                        .query_nodes(read, window.view, &query, Some(deadline))
                        .await
                        .map_err(fault)?;
                    let revision = current_revision(&svc, window.view).await?;
                    Ok((outcome, revision))
                })
                .await?;
                let items: Vec<Value> = outcome.iter().map(node_json).collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), json!(graph_name));
                out.insert("revision".to_owned(), json!(revision));
                out.insert("nodes".to_owned(), Value::Array(items));
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
