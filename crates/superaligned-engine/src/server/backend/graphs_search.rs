use std::future::Future;
use std::time::Duration;

use crate::core::access::Read;
use crate::core::search::nodes::parse_where;
use crate::core::telemetry;
use crate::core::telemetry::otlp::{AttrValue, SpanKind};
use crate::service::fault::Fault;
use crate::service::service::{NodeQuery, NodeView, Ranked, SearchTaskContext};
use crate::store::port::StorageLike;
use serde_json::{Map, Value, json};

use super::graphs::{node_json, opt_bool, opt_str, parse_as_of_param, req_str};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

const MAX_RESULTS: usize = 1000;
const MAX_OFFSET: u64 = 1_000_000;
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MAX_TIMEOUT_MS: u64 = 30_000;

struct Window {
    view: NodeView,
    limit: usize,
    offset: usize,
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
    let offset = body_uint(obj, "offset", 0, 0, MAX_OFFSET)?;
    let timeout = body_uint(obj, "timeout_ms", DEFAULT_TIMEOUT_MS, 1, MAX_TIMEOUT_MS)?;
    Ok(Window {
        view: NodeView { revision, as_of_ms },
        limit: usize::try_from(limit).unwrap_or(MAX_RESULTS),
        offset: usize::try_from(offset).unwrap_or(MAX_OFFSET as usize),
        timeout: Duration::from_millis(timeout),
    })
}

fn req_text(obj: &Map<String, Value>) -> Result<&str, Fail> {
    req_str(obj, "text", "search")
}

fn parse_search_task_context(obj: &Map<String, Value>) -> Result<bool, Fail> {
    match obj.get("taskContext") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(s)) => match s.trim() {
            "use" => Ok(true),
            "off" => Ok(false),
            other => Err(Fail::range(format!(
                "taskContext must be \"off\" or \"use\", got {other:?}"
            ))),
        },
        Some(_) => Err(Fail::range("taskContext must be \"off\" or \"use\"")),
    }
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
        replaced: opt_bool(obj, "replaced")?.unwrap_or(false),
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
    out.insert("node".to_owned(), node_json(&hit.node));
    Value::Object(out)
}

fn ranking_json(
    graph: &str,
    revision: i64,
    hits: &[Ranked],
    has_more: bool,
    next_offset: Option<usize>,
) -> Value {
    let mut out = Map::new();
    out.insert("graph".to_owned(), json!(graph));
    out.insert("revision".to_owned(), json!(revision));
    out.insert(
        "hits".to_owned(),
        Value::Array(hits.iter().map(hit_json).collect()),
    );
    out.insert("has_more".to_owned(), Value::Bool(has_more));
    if let Some(next) = next_offset {
        out.insert("next_offset".to_owned(), json!(next));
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

pub(super) async fn handle(b: &ServiceBackend, c: &Call<'_>) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/graphs/{graph}/search/lexical" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 10)?;
                let text = req_text(obj)?;
                let use_task_context = parse_search_task_context(obj)?;
                let session_key = opt_str(obj, "sessionKey")?;
                let workspace = opt_str(obj, "workspace")?;
                let fetch_cap = window.offset.saturating_add(window.limit).saturating_add(1);
                let svc = b.graph_service(graph_name).await?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (ranking, revision) = telemetry::in_span_with_outcome(
                    "memory.search_lexical",
                    SpanKind::Internal,
                    vec![(
                        "superaligned.graph".to_owned(),
                        AttrValue::Str(graph_name.to_owned()),
                    )],
                    |(r, _)| {
                        vec![(
                            "superaligned.hits".to_owned(),
                            AttrValue::Int(r.hits.len() as i64),
                        )]
                    },
                    timed(&window, deadline, async {
                        let ranking = svc
                            .search_lexical_with_task_context(
                                read,
                                window.view,
                                text,
                                fetch_cap,
                                Some(deadline),
                                SearchTaskContext {
                                    use_task_context,
                                    session_key: session_key.as_deref(),
                                    workspace: workspace.as_deref(),
                                },
                            )
                            .await
                            .map_err(fault)?;
                        let revision = current_revision(&svc, window.view).await?;
                        Ok((ranking, revision))
                    }),
                )
                .await?;
                let mut hits: Vec<Ranked> = ranking.hits.into_iter().skip(window.offset).collect();
                let has_more = hits.len() > window.limit;
                if has_more {
                    hits.truncate(window.limit);
                }
                let next_offset = has_more.then(|| window.offset.saturating_add(hits.len()));
                Ok(Out::Json(ranking_json(
                    graph_name,
                    revision,
                    &hits,
                    has_more,
                    next_offset,
                )))
            }
            .await
        }
        "POST /v1/graphs/{graph}/query" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = body_object(c)?;
                let window = parse_window(obj, 100)?;
                let fetch_cap = window.offset.saturating_add(window.limit).saturating_add(1);
                let query = parse_query(obj, fetch_cap)?;
                let svc = b.graph_service(graph_name).await?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (outcome, revision) = telemetry::in_span_with_outcome(
                    "memory.query",
                    SpanKind::Internal,
                    vec![(
                        "superaligned.graph".to_owned(),
                        AttrValue::Str(graph_name.to_owned()),
                    )],
                    |(o, _)| {
                        vec![(
                            "superaligned.hits".to_owned(),
                            AttrValue::Int(o.len() as i64),
                        )]
                    },
                    timed(&window, deadline, async {
                        let outcome = svc
                            .query_nodes(read, window.view, &query, Some(deadline))
                            .await
                            .map_err(fault)?;
                        let revision = current_revision(&svc, window.view).await?;
                        Ok((outcome, revision))
                    }),
                )
                .await?;
                let mut nodes: Vec<_> = outcome.into_iter().skip(window.offset).collect();
                let has_more = nodes.len() > window.limit;
                if has_more {
                    nodes.truncate(window.limit);
                }
                let items: Vec<Value> = nodes.iter().map(node_json).collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), json!(graph_name));
                out.insert("revision".to_owned(), json!(revision));
                out.insert("nodes".to_owned(), Value::Array(items));
                out.insert("has_more".to_owned(), Value::Bool(has_more));
                if has_more {
                    out.insert(
                        "next_offset".to_owned(),
                        json!(window.offset.saturating_add(nodes.len())),
                    );
                }
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
