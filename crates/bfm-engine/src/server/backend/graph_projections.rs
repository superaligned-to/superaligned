//! `/v1/graphs/{graph}/projections`: projection definitions of one graph.
//! Reading needs `read`; changing a definition needs `ontology-admin`.

use crate::core::access::{OntologyAdmin, Read};
use crate::core::graph_projection::Subgraph;
use crate::service::fault::Fault;
use crate::store::port::{StorageLike, StoredProjection};
use serde_json::{Value, json};

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn projection_json(p: &StoredProjection) -> Value {
    let mut out = json!({
        "name": p.name,
        "version": p.version,
        "definition": p.definition,
        "created_at": p.created_at,
    });
    if let Some(by) = &p.created_by {
        out["created_by"] = json!(by);
    }
    if p.deleted {
        out["deleted"] = json!(true);
    }
    out
}

fn subgraph_json(sub: &Subgraph) -> Value {
    let nodes: Vec<Value> = sub
        .nodes
        .iter()
        .map(|n| json!({ "id": n.id, "type": n.kind }))
        .collect();
    let edges: Vec<Value> = sub
        .edges
        .iter()
        .map(|e| {
            json!({
                "id": e.id,
                "type": e.kind,
                "from": e.from,
                "to": e.to,
                "weight": e.weight,
            })
        })
        .collect();
    json!({ "nodes": nodes, "edges": edges })
}

fn number_param(c: &Call<'_>, field: &str) -> Result<Option<i64>, Fail> {
    let Some(raw) = c.url.get(field).map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let n = raw
        .parse::<i64>()
        .map_err(|_| Fail::range(format!("invalid {field}: {raw}")))?;
    if n < 0 {
        return Err(Fail::range(format!(
            "{field} must be non-negative, got {n}"
        )));
    }
    Ok(Some(n))
}

fn extract_definition(body: &Value) -> Result<&Value, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    if let Some(def) = obj.get("definition") {
        for key in obj.keys() {
            if key != "definition" {
                return Err(Fail::range(format!("definition has unknown field {key}")));
            }
        }
        return Ok(def);
    }
    if obj.is_empty() {
        return Err(Fail::range("definition is required"));
    }
    Ok(body)
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/graphs/{graph}/projections" => {
            async {
                let read = c.permit::<Read>()?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let items = svc.list_projections(read).await.map_err(fault)?;
                let items: Vec<Value> = items.iter().map(projection_json).collect();
                Ok(Out::Json(
                    json!({ "graph": graph_name, "projections": items }),
                ))
            }
            .await
        }
        "PUT /v1/graphs/{graph}/projections/{id}" => {
            async {
                let admin = c.permit::<OntologyAdmin>()?;
                let name =
                    c.id.ok_or_else(|| Fail::range("projection name is required"))?;
                let definition = extract_definition(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let (stored, written) = svc
                    .put_projection(admin, name, definition)
                    .await
                    .map_err(fault)?;
                let code = if written { 201 } else { 200 };
                Ok(Out::Coded(code, projection_json(&stored)))
            }
            .await
        }
        "GET /v1/graphs/{graph}/projections/{id}" => {
            async {
                let read = c.permit::<Read>()?;
                let name =
                    c.id.ok_or_else(|| Fail::range("projection name is required"))?;
                let version = number_param(c, "version")?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let stored = svc
                    .get_projection(read, name, version)
                    .await
                    .map_err(fault)?;
                Ok(Out::Json(projection_json(&stored)))
            }
            .await
        }
        "DELETE /v1/graphs/{graph}/projections/{id}" => {
            async {
                let admin = c.permit::<OntologyAdmin>()?;
                let name =
                    c.id.ok_or_else(|| Fail::range("projection name is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                if !svc.delete_projection(admin, name).await.map_err(fault)? {
                    return Err(Fail::new(404, format!("projection {name} does not exist")));
                }
                Ok(Out::Json(json!({ "name": name, "deleted": true })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/projections/{id}/versions" => {
            async {
                let read = c.permit::<Read>()?;
                let name =
                    c.id.ok_or_else(|| Fail::range("projection name is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let history = svc.projection_history(read, name).await.map_err(fault)?;
                let items: Vec<Value> = history.iter().map(projection_json).collect();
                Ok(Out::Json(json!({ "name": name, "versions": items })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/projections/{id}/resolve" => {
            async {
                let read = c.permit::<Read>()?;
                let name =
                    c.id.ok_or_else(|| Fail::range("projection name is required"))?;
                let version = number_param(c, "version")?;
                let revision = number_param(c, "revision")?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let resolved = svc
                    .resolve_projection(read, name, version, revision)
                    .await
                    .map_err(fault)?;
                let mut body = subgraph_json(&resolved.subgraph);
                body["graph"] = json!(graph_name);
                body["projection"] = json!(resolved.projection.name);
                body["version"] = json!(resolved.projection.version);
                body["revision"] = json!(resolved.revision);
                body["digest"] = json!(resolved.subgraph.digest());
                Ok(Out::Json(body))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
