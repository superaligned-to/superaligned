use std::collections::{BTreeMap, BTreeSet};

use crate::core::access::Read;
use crate::core::graph::traverse::{Direction, Seed, TraversalHit};
use crate::core::json::num;
use crate::core::temporal::parse_instant;
use crate::service::fault::Fault;
use crate::service::service::{GraphTraverseOutcome, GraphTraverseRequest};
use crate::store::port::StorageLike;
use serde_json::{Map, Value, json};

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn req_obj(body: &Value) -> Result<&Map<String, Value>, Fail> {
    body.as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))
}

fn opt_usize(obj: &Map<String, Value>, field: &str) -> Result<Option<usize>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| Fail::range(format!("{field} must be a non-negative integer")))?;
            let val =
                usize::try_from(n).map_err(|_| Fail::range(format!("{field} is out of range")))?;
            Ok(Some(val))
        }
    }
}

fn opt_f64(obj: &Map<String, Value>, field: &str) -> Result<Option<f64>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let val = v
                .as_f64()
                .ok_or_else(|| Fail::range(format!("{field} must be a number")))?;
            Ok(Some(val))
        }
    }
}

fn parse_seeds(val: Option<&Value>) -> Result<Vec<Seed>, Fail> {
    let arr = val
        .and_then(Value::as_array)
        .ok_or_else(|| Fail::range("seeds must be a non-empty array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            Value::String(id) => out.push(Seed {
                id: id.trim().to_owned(),
                score: 1.0,
            }),
            Value::Object(m) => {
                let id = m
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("seed.id must be a non-empty string"))?;
                let score = match m.get("score") {
                    None | Some(Value::Null) => 1.0,
                    Some(v) => v
                        .as_f64()
                        .ok_or_else(|| Fail::range("seed.score must be a number"))?,
                };
                out.push(Seed {
                    id: id.to_owned(),
                    score,
                });
            }
            _ => {
                return Err(Fail::range(
                    "seeds elements must be node id strings or {\"id\", \"score\"?} objects",
                ));
            }
        }
    }
    Ok(out)
}

fn parse_edge_types(val: Option<&Value>) -> Result<Option<BTreeSet<String>>, Fail> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut set = BTreeSet::new();
            for item in arr {
                let raw = item
                    .as_str()
                    .ok_or_else(|| Fail::range("edge_types elements must be strings"))?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(Fail::range("edge_types elements must be non-empty strings"));
                }
                set.insert(trimmed.to_owned());
            }
            Ok(Some(set))
        }
        Some(_) => Err(Fail::range("edge_types must be an array of strings")),
    }
}

fn parse_edge_weights(val: Option<&Value>) -> Result<BTreeMap<String, f64>, Fail> {
    match val {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let w = v
                    .as_f64()
                    .ok_or_else(|| Fail::range(format!("edge_weights.{k} must be a number")))?;
                out.insert(k.clone(), w);
            }
            Ok(out)
        }
        Some(_) => Err(Fail::range(
            "edge_weights must be an object mapping edge types to numbers",
        )),
    }
}

fn parse_direction(val: Option<&Value>) -> Result<Direction, Fail> {
    match val {
        None | Some(Value::Null) => Ok(Direction::Outgoing),
        Some(Value::String(s)) => match s.as_str() {
            "outgoing" => Ok(Direction::Outgoing),
            "incoming" => Ok(Direction::Incoming),
            "both" => Ok(Direction::Both),
            other => Err(Fail::range(format!(
                "invalid direction {other:?}; expected \"outgoing\", \"incoming\", or \"both\""
            ))),
        },
        Some(_) => Err(Fail::range("direction must be a string")),
    }
}

fn parse_revision(obj: &Map<String, Value>, c: &Call<'_>) -> Result<Option<i64>, Fail> {
    let body_rev = match obj.get("revision") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let rev = v
                .as_i64()
                .ok_or_else(|| Fail::range("revision must be a non-negative integer"))?;
            if rev < 0 {
                return Err(Fail::range(format!(
                    "revision must be non-negative, got {rev}"
                )));
            }
            Some(rev)
        }
    };
    let url_rev = match c
        .url
        .get("revision")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => {
            let rev = raw
                .parse::<i64>()
                .map_err(|_| Fail::range(format!("invalid revision: {raw}")))?;
            if rev < 0 {
                return Err(Fail::range(format!(
                    "revision must be non-negative, got {rev}"
                )));
            }
            Some(rev)
        }
    };
    match (body_rev, url_rev) {
        (Some(b), Some(u)) if b != u => Err(Fail::range(format!(
            "conflicting revision in query ({u}) and body ({b})"
        ))),
        (Some(b), _) => Ok(Some(b)),
        (None, u) => Ok(u),
    }
}

fn parse_as_of(obj: &Map<String, Value>, c: &Call<'_>) -> Result<Option<f64>, Fail> {
    let body_as_of = match obj.get("as_of") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(Fail::range("as_of must be a non-empty ISO-8601 timestamp"));
            }
            let ms = parse_instant(trimmed).ok_or_else(|| {
                Fail::range(format!("invalid as_of ISO-8601 timestamp: {trimmed}"))
            })?;
            Some(ms)
        }
        Some(_) => return Err(Fail::range("as_of must be an ISO-8601 string")),
    };
    let url_as_of = match c.url.get("as_of").map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => Some(
            parse_instant(raw)
                .ok_or_else(|| Fail::range(format!("invalid as_of ISO-8601 timestamp: {raw}")))?,
        ),
    };
    match (body_as_of, url_as_of) {
        (Some(b), Some(u)) if (b - u).abs() > f64::EPSILON => {
            Err(Fail::range("conflicting as_of in query and request body"))
        }
        (Some(b), _) => Ok(Some(b)),
        (None, u) => Ok(u),
    }
}

fn hit_json(hit: &TraversalHit) -> Value {
    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(hit.id.clone()));
    out.insert("score".to_owned(), num(hit.score));
    out.insert("hops".to_owned(), Value::from(hit.hops));
    if let Some(via) = &hit.via {
        out.insert("via".to_owned(), Value::String(via.clone()));
    }
    if let Some(from) = &hit.from {
        out.insert("from".to_owned(), Value::String(from.clone()));
    }
    Value::Object(out)
}

fn traverse_json(outcome: GraphTraverseOutcome) -> Value {
    let hits: Vec<Value> = outcome.hits.iter().map(hit_json).collect();
    json!({
        "graph": outcome.graph,
        "revision": outcome.revision,
        "as_of": outcome.as_of,
        "hits": hits,
        "telemetry": {
            "deepest_hop": outcome.telemetry.deepest_hop,
            "exhausted": outcome.telemetry.exhausted,
            "nodes_visited": outcome.summary.nodes_visited,
            "edges_walked": outcome.summary.edges_walked,
            "skipped_by_max_nodes": outcome.telemetry.skipped_by_max_nodes,
            "capped_by_max_nodes": outcome.telemetry.capped_by_max_nodes,
            "stopped_by_max_edges": outcome.summary.stopped_by_max_edges,
            "culled_by_score": outcome.telemetry.culled_by_score,
            "evicted_by_beam": outcome.telemetry.evicted_by_beam,
        }
    })
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/graphs/{graph}/traverse" => {
            async {
                let read = c.permit::<Read>()?;
                let obj = req_obj(c.body)?;
                let req = GraphTraverseRequest {
                    seeds: parse_seeds(obj.get("seeds"))?,
                    edge_types: parse_edge_types(obj.get("edge_types"))?,
                    edge_weights: parse_edge_weights(obj.get("edge_weights"))?,
                    direction: parse_direction(obj.get("direction"))?,
                    max_hops: opt_usize(obj, "max_hops")?,
                    beam_width: opt_usize(obj, "beam_width")?,
                    min_score: opt_f64(obj, "min_score")?,
                    hop_decay: opt_f64(obj, "hop_decay")?,
                    max_nodes: opt_usize(obj, "max_nodes")?,
                    max_edges: opt_usize(obj, "max_edges")?,
                    revision: parse_revision(obj, c)?,
                    as_of_ms: parse_as_of(obj, c)?,
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let outcome = svc.traverse_graph(read, &req, None).await.map_err(fault)?;
                Ok(Out::Json(traverse_json(outcome)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
