use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

use bfm_core::access::Read;
use bfm_core::search::community::CommunityMode;
use bfm_core::search::nodes::parse_where;
use bfm_service::fault::Fault;
use bfm_service::service::{
    CommunityQuerySummary, CommunityRetrieval, HybridQuery, NodeQuery, NodeView, Probe, Ranked,
    Ranking,
};
use bfm_store::port::StorageLike;
use serde_json::{Map, Value, json};

use super::graphs::{node_json, opt_str, parse_as_of_param, parse_vector, req_str};
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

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

fn parse_weights(obj: &Map<String, Value>) -> Result<(f64, f64, Option<f64>), Fail> {
    let Some(raw) = obj.get("weights").filter(|v| !v.is_null()) else {
        return Ok((1.0, 1.0, None));
    };
    let map = raw
        .as_object()
        .ok_or_else(|| Fail::range("weights must be an object"))?;
    for key in map.keys() {
        if key != "lexical" && key != "vector" && key != "community" {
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
    let community = match map.get("community") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|w| w.is_finite() && *w >= 0.0)
                .ok_or_else(|| {
                    Fail::range("weights.community must be a non-negative number")
                })?,
        ),
    };
    Ok((
        read_weight("lexical", 1.0)?,
        read_weight("vector", 1.0)?,
        community,
    ))
}

fn parse_non_neg_i32(v: &Value, field: &str) -> Result<i32, Fail> {
    let n = v
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| Fail::range(format!("{field} must be a non-negative integer")))?;
    i32::try_from(n).map_err(|_| Fail::range(format!("{field} is too large")))
}

fn parse_community(
    obj: &Map<String, Value>,
    allow_weight: bool,
) -> Result<Option<CommunityRetrieval>, Fail> {
    let Some(raw) = obj.get("community").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let map = raw
        .as_object()
        .ok_or_else(|| Fail::range("community must be an object"))?;
    for key in map.keys() {
        let ok = matches!(
            key.as_str(),
            "run_id" | "level" | "expand" | "community_id" | "community_ids"
        ) || (allow_weight && key == "weight");
        if !ok {
            return Err(Fail::range(format!("unknown community field: {key}")));
        }
    }
    let run_id = match map.get("run_id") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        _ => return Err(Fail::range("community.run_id must be a non-empty string")),
    };
    let level = match map.get("level") {
        None | Some(Value::Null) => 0,
        Some(v) => parse_non_neg_i32(v, "community.level")?,
    };
    let expand = match map.get("expand") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(Fail::range("community.expand must be a boolean")),
    };
    let community_id = match map.get("community_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_non_neg_i32(v, "community.community_id")?),
    };
    let community_ids = match map.get("community_ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                return Err(Fail::range(
                    "community.community_ids must be a non-empty array of integers",
                ));
            }
            let mut set = BTreeSet::new();
            for item in arr {
                set.insert(parse_non_neg_i32(item, "community.community_ids[]")?);
            }
            Some(set)
        }
        Some(_) => {
            return Err(Fail::range(
                "community.community_ids must be an array of non-negative integers",
            ));
        }
    };
    if community_id.is_some() && community_ids.is_some() {
        return Err(Fail::range(
            "send either community.community_id or community.community_ids, not both",
        ));
    }
    if expand && (community_id.is_some() || community_ids.is_some()) {
        return Err(Fail::range(
            "community.expand cannot be combined with community_id or community_ids",
        ));
    }
    let weight = if allow_weight {
        match map.get("weight") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_f64()
                    .filter(|w| w.is_finite() && *w >= 0.0)
                    .ok_or_else(|| {
                        Fail::range("community.weight must be a non-negative number")
                    })?,
            ),
        }
    } else {
        None
    };
    let mode = if expand {
        CommunityMode::Expand
    } else if let Some(cid) = community_id {
        CommunityMode::Filter(BTreeSet::from([cid]))
    } else if let Some(cids) = community_ids {
        CommunityMode::Filter(cids)
    } else {
        CommunityMode::Annotate
    };
    Ok(Some(CommunityRetrieval {
        run_id,
        level,
        mode,
        weight,
    }))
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
    let community = parse_community(obj, false)?;
    Ok(NodeQuery {
        kind,
        conditions,
        order_by,
        limit,
        community,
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
    if let Some(meta) = &hit.community {
        let mut cm = Map::new();
        cm.insert("run_id".to_owned(), json!(meta.run_id));
        cm.insert("level".to_owned(), json!(meta.level));
        cm.insert("community_id".to_owned(), json!(meta.community_id));
        cm.insert("expanded".to_owned(), json!(meta.expanded));
        if let Some(seed_id) = &meta.seed_node_id {
            cm.insert("seed_node_id".to_owned(), json!(seed_id));
        }
        out.insert("community".to_owned(), Value::Object(cm));
    }
    out.insert("node".to_owned(), node_json(&hit.node));
    Value::Object(out)
}

fn community_query_json(summary: &CommunityQuerySummary) -> Value {
    let memberships: Vec<Value> = summary
        .memberships
        .iter()
        .map(|m| {
            json!({
                "node_id": m.node_id,
                "community_id": m.community_id,
                "expanded": m.expanded,
            })
        })
        .collect();
    json!({
        "run_id": summary.run_id,
        "level": summary.level,
        "mode": summary.mode,
        "community_ids": summary.community_ids,
        "expanded_count": summary.expanded_count,
        "memberships": memberships,
    })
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
    svc: &bfm_service::service::MemoryService<S>,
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
                let community = parse_community(obj, true)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (ranking, revision) = timed(&window, deadline, async {
                    let ranking = svc
                        .search_vector(
                            read,
                            window.view,
                            probe,
                            window.limit,
                            community.as_ref(),
                            deadline,
                        )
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
                let community = parse_community(obj, true)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let (ranking, revision) = timed(&window, deadline, async {
                    let ranking = svc
                        .search_lexical(
                            read,
                            window.view,
                            text,
                            window.limit,
                            community.as_ref(),
                            Some(deadline),
                        )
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
                let (lexical_weight, vector_weight, weights_community) = parse_weights(obj)?;
                let mut community = parse_community(obj, true)?;
                if let Some(w) = weights_community {
                    match community.as_mut() {
                        Some(cr) => {
                            if cr.weight.is_some() {
                                return Err(Fail::range(
                                    "specify community weight in either weights.community or community.weight, not both",
                                ));
                            }
                            cr.weight = Some(w);
                        }
                        None => {
                            if w > 0.0 {
                                return Err(Fail::range(
                                    "weights.community requires a community object with run_id",
                                ));
                            }
                        }
                    }
                }
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let deadline = tokio::time::Instant::now() + window.timeout;
                let query = HybridQuery {
                    text,
                    probe,
                    lexical_weight,
                    vector_weight,
                    community: community.as_ref(),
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
                        .query_nodes_detailed(read, window.view, &query, Some(deadline))
                        .await
                        .map_err(fault)?;
                    let revision = current_revision(&svc, window.view).await?;
                    Ok((outcome, revision))
                })
                .await?;
                let items: Vec<Value> = outcome.nodes.iter().map(node_json).collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), json!(graph_name));
                out.insert("revision".to_owned(), json!(revision));
                out.insert("nodes".to_owned(), Value::Array(items));
                if let Some(summary) = &outcome.community {
                    out.insert("community".to_owned(), community_query_json(summary));
                }
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
