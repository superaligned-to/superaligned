//! `/v1/graphs/{graph}/communities/...`: derived community detection runs
//! pinned to a graph revision. Reading and running need `read`; deleting a
//! stored run needs `write`.

use bfm_core::access::{Read, Write};
use bfm_core::graph::community::{CommunityEvent, CommunityEvolution, CommunityOverlap};
use bfm_service::fault::Fault;
use bfm_service::service::{
    CommunityEvolutionOutcome, CommunityEvolutionRequest, CommunityLevelDetail,
    CommunityMembersOutcome, CommunityMembersRequest, CommunityRunOutcome, CommunityRunRequest,
};
use bfm_store::port::{
    StorageLike, StoredCommunityLevel, StoredCommunityMember, StoredCommunityRun,
};
use serde_json::{Map, Value, json};

use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

fn run_json(run: &StoredCommunityRun, graph: &str) -> Value {
    let mut out = json!({
        "id": run.id,
        "graph": graph,
        "run_key": run.run_key,
        "revision": run.revision,
        "parameters": run.parameters,
        "seed": run.seed,
        "node_count": run.node_count,
        "edge_count": run.edge_count,
        "level_count": run.level_count,
        "capped": run.capped,
        "created_at": run.created_at,
    });
    if let Some(proj) = &run.projection_name {
        out["projection"] = json!(proj);
    }
    if let Some(ver) = run.projection_version {
        out["projection_version"] = json!(ver);
    }
    if let Some(by) = &run.created_by {
        out["created_by"] = json!(by);
    }
    out
}

fn level_summary_json(lvl: &StoredCommunityLevel) -> Value {
    json!({
        "level": lvl.level,
        "community_count": lvl.community_count,
        "modularity": lvl.modularity,
    })
}

fn run_with_levels_json(
    run: &StoredCommunityRun,
    levels: &[StoredCommunityLevel],
    graph: &str,
    cached: Option<bool>,
) -> Value {
    let mut out = run_json(run, graph);
    out["levels"] = Value::Array(levels.iter().map(level_summary_json).collect());
    if let Some(c) = cached {
        out["cached"] = json!(c);
    }
    out
}

fn level_detail_json(detail: &CommunityLevelDetail) -> Value {
    let communities: Vec<Value> = detail
        .communities
        .iter()
        .map(|c| {
            let mut item = json!({
                "community_id": c.community_id,
                "size": c.size,
            });
            if let Some(parent) = c.parent_community_id {
                item["parent_community_id"] = json!(parent);
            }
            item
        })
        .collect();
    json!({
        "level": detail.level,
        "community_count": detail.community_count,
        "modularity": detail.modularity,
        "communities": communities,
    })
}

fn member_json(m: &StoredCommunityMember) -> Value {
    json!({
        "level": m.level,
        "node_id": m.node_id,
        "community_id": m.community_id,
    })
}

fn members_outcome_json(out: &CommunityMembersOutcome) -> Value {
    let mut body = json!({
        "graph": out.graph,
        "run_id": out.run_id,
        "revision": out.revision,
        "members": out.members.iter().map(member_json).collect::<Vec<_>>(),
    });
    if let Some(level) = out.level {
        body["level"] = json!(level);
    }
    body
}

fn overlap_json(o: &CommunityOverlap) -> Value {
    json!({
        "from_community": o.from_community,
        "to_community": o.to_community,
        "shared_nodes": o.shared_nodes,
        "from_size": o.from_size,
        "to_size": o.to_size,
        "jaccard": o.jaccard,
    })
}

fn event_json(e: &CommunityEvent) -> Value {
    json!({
        "kind": e.kind.as_str(),
        "from_communities": e.from_communities,
        "to_communities": e.to_communities,
        "shared_nodes": e.shared_nodes,
        "jaccard": e.jaccard,
    })
}

fn evolution_json(out: &CommunityEvolutionOutcome) -> Value {
    let ev: &CommunityEvolution = &out.evolution;
    json!({
        "graph": out.graph,
        "from": {
            "run_id": out.from.run_id,
            "revision": out.from.revision,
            "level": out.from.level,
            "community_count": out.from.community_count,
            "node_count": out.from.node_count,
        },
        "to": {
            "run_id": out.to.run_id,
            "revision": out.to.revision,
            "level": out.to.level,
            "community_count": out.to.community_count,
            "node_count": out.to.node_count,
        },
        "shared_node_count": ev.shared_node_count,
        "added_nodes": ev.added_nodes,
        "removed_nodes": ev.removed_nodes,
        "overlaps": ev.overlaps.iter().map(overlap_json).collect::<Vec<_>>(),
        "events": ev.events.iter().map(event_json).collect::<Vec<_>>(),
    })
}

fn opt_i64(c: &Call<'_>, field: &str) -> Result<Option<i64>, Fail> {
    let Some(raw) = c.url.get(field).map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<i64>()
        .map(Some)
        .map_err(|_| Fail::range(format!("invalid {field}: {raw}")))
}

fn opt_i32(c: &Call<'_>, field: &str) -> Result<Option<i32>, Fail> {
    let Some(raw) = c.url.get(field).map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<i32>()
        .map(Some)
        .map_err(|_| Fail::range(format!("invalid {field}: {raw}")))
}

fn opt_body_i64(obj: &Map<String, Value>, field: &str) -> Result<Option<i64>, Fail> {
    let Some(val) = obj.get(field) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_i64()
        .map(Some)
        .ok_or_else(|| Fail::range(format!("{field} must be an integer")))
}

fn opt_body_u64(obj: &Map<String, Value>, field: &str) -> Result<Option<u64>, Fail> {
    let Some(val) = obj.get(field) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_u64()
        .map(Some)
        .ok_or_else(|| Fail::range(format!("{field} must be a non-negative integer")))
}

fn opt_body_usize(obj: &Map<String, Value>, field: &str) -> Result<Option<usize>, Fail> {
    let Some(v) = opt_body_u64(obj, field)? else {
        return Ok(None);
    };
    usize::try_from(v)
        .map(Some)
        .map_err(|_| Fail::range(format!("{field} is out of range")))
}

fn opt_body_f64(obj: &Map<String, Value>, field: &str) -> Result<Option<f64>, Fail> {
    let Some(val) = obj.get(field) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_f64()
        .map(Some)
        .ok_or_else(|| Fail::range(format!("{field} must be a number")))
}

fn opt_body_str(obj: &Map<String, Value>, field: &str) -> Result<Option<String>, Fail> {
    let Some(val) = obj.get(field) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let s = val
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::range(format!("{field} must be a non-empty string")))?;
    Ok(Some(s.to_owned()))
}

fn parse_run_request(body: &Value) -> Result<CommunityRunRequest, Fail> {
    let obj = match body {
        Value::Null => return Ok(CommunityRunRequest::default()),
        Value::Object(map) => map,
        _ => return Err(Fail::range("request body must be a JSON object")),
    };
    const ALLOWED: [&str; 8] = [
        "revision",
        "projection",
        "projection_version",
        "resolution",
        "max_iterations",
        "max_nodes",
        "max_edges",
        "seed",
    ];
    for key in obj.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(Fail::range(format!("unknown field {key}")));
        }
    }
    Ok(CommunityRunRequest {
        revision: opt_body_i64(obj, "revision")?,
        projection: opt_body_str(obj, "projection")?,
        projection_version: opt_body_i64(obj, "projection_version")?,
        resolution: opt_body_f64(obj, "resolution")?,
        max_iterations: opt_body_usize(obj, "max_iterations")?,
        max_nodes: opt_body_usize(obj, "max_nodes")?,
        max_edges: opt_body_usize(obj, "max_edges")?,
        seed: opt_body_u64(obj, "seed")?,
    })
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/graphs/{graph}/communities/runs" => {
            async {
                let read = c.permit::<Read>()?;
                let req = parse_run_request(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let CommunityRunOutcome {
                    graph,
                    run,
                    levels,
                    created,
                } = svc.run_communities(read, req).await.map_err(fault)?;
                let code = if created { 201 } else { 200 };
                Ok(Out::Coded(
                    code,
                    run_with_levels_json(&run, &levels, &graph, Some(!created)),
                ))
            }
            .await
        }
        "GET /v1/graphs/{graph}/communities/runs" => {
            async {
                let read = c.permit::<Read>()?;
                let limit = opt_i64(c, "limit")?;
                let offset = opt_i64(c, "offset")?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let runs = svc
                    .list_community_runs(read, limit, offset)
                    .await
                    .map_err(fault)?;
                let items: Vec<Value> = runs.iter().map(|r| run_json(r, graph_name)).collect();
                Ok(Out::Json(json!({ "graph": graph_name, "runs": items })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/communities/runs/{id}" => {
            async {
                let read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("run id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let (run, levels) = svc.get_community_run(read, id).await.map_err(fault)?;
                Ok(Out::Json(run_with_levels_json(
                    &run, &levels, graph_name, None,
                )))
            }
            .await
        }
        "DELETE /v1/graphs/{graph}/communities/runs/{id}" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("run id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                if !svc.delete_community_run(write, id).await.map_err(fault)? {
                    return Err(Fail::new(
                        404,
                        format!("community run {id} does not exist"),
                    ));
                }
                Ok(Out::Json(
                    json!({ "graph": graph_name, "id": id, "deleted": true }),
                ))
            }
            .await
        }
        "POST /v1/graphs/{graph}/communities/runs/{id}/cancel" => {
            async {
                let read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("run id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let cancelled = svc.cancel_community_run(read, id).map_err(fault)?;
                Ok(Out::Json(
                    json!({ "graph": graph_name, "id": id, "cancelled": cancelled }),
                ))
            }
            .await
        }
        "GET /v1/graphs/{graph}/communities/runs/{id}/levels" => {
            async {
                let read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("run id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let (run, details) = svc.get_community_levels(read, id).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "run_id": run.id,
                    "revision": run.revision,
                    "levels": details.iter().map(level_detail_json).collect::<Vec<_>>(),
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/communities/runs/{id}/members" => {
            async {
                let read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("run id is required"))?;
                let req = CommunityMembersRequest {
                    level: opt_i32(c, "level")?,
                    community_id: opt_i32(c, "community")?,
                    node_id: c
                        .url
                        .get("node_id")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    limit: opt_i64(c, "limit")?,
                    offset: opt_i64(c, "offset")?,
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let res = svc
                    .get_community_members(read, id, req)
                    .await
                    .map_err(fault)?;
                Ok(Out::Json(members_outcome_json(&res)))
            }
            .await
        }
        "GET /v1/graphs/{graph}/communities/evolution" => {
            async {
                let read = c.permit::<Read>()?;
                let from_run_id = c
                    .url
                    .get("from")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("query parameter 'from' is required"))?
                    .to_owned();
                let to_run_id = c
                    .url
                    .get("to")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("query parameter 'to' is required"))?
                    .to_owned();
                let req = CommunityEvolutionRequest {
                    from_run_id,
                    to_run_id,
                    from_level: opt_i32(c, "from_level")?,
                    to_level: opt_i32(c, "to_level")?,
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let res = svc.community_evolution(read, req).await.map_err(fault)?;
                Ok(Out::Json(evolution_json(&res)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
