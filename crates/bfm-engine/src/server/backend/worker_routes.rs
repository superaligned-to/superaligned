use crate::core::access::{Read, Write};
use crate::core::entity_alias::{AliasEntry, Verdict};
use crate::service::fault::Fault;
use crate::service::service::{ProvenanceSearchRequest, RecordTurnInput};
use crate::service::sources::turn_id;
use crate::store::port::StorageLike;
use serde_json::{Map, Value, json};

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn fault(e: Fault) -> Fail {
    fail_of(&e)
}

fn opt_str<'a>(obj: &'a Map<String, Value>, field: &str) -> Result<Option<&'a str>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(Fail::range(format!("{field} must be a string"))),
    }
}

fn req_non_empty<'a>(obj: &'a Map<String, Value>, field: &str) -> Result<&'a str, Fail> {
    match obj.get(field) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.as_str()),
        _ => Err(Fail::range(format!("{field} must be a non-empty string"))),
    }
}

fn opt_str_list(obj: &Map<String, Value>, field: &str) -> Result<Option<Vec<String>>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let s = item
                    .as_str()
                    .ok_or_else(|| Fail::range(format!("{field}[{i}] must be a string")))?;
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(Fail::range(format!("{field} must be an array of strings"))),
    }
}

fn parse_alias_entries(body: &Value) -> Result<Vec<AliasEntry>, Fail> {
    let items = body
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| Fail::range("entries must be an array"))?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| Fail::range(format!("entries[{i}] must be an object")))?;
        let from = req_non_empty(obj, "from")
            .map_err(|_| Fail::range(format!("entries[{i}].from must be a non-empty string")))?;
        let to = req_non_empty(obj, "to")
            .map_err(|_| Fail::range(format!("entries[{i}].to must be a non-empty string")))?;
        let verdict = match obj.get("verdict").and_then(Value::as_str) {
            Some("same") => Verdict::Same,
            Some("distinct") => Verdict::Distinct,
            _ => {
                return Err(Fail::range(format!(
                    "entries[{i}].verdict must be \"same\" or \"distinct\""
                )));
            }
        };
        let at = opt_str(obj, "at")
            .map_err(|_| Fail::range(format!("entries[{i}].at must be a string")))?
            .unwrap_or("")
            .to_owned();
        let reason = opt_str(obj, "reason")
            .map_err(|_| Fail::range(format!("entries[{i}].reason must be a string")))?
            .map(str::to_owned);
        out.push(AliasEntry {
            from: from.to_owned(),
            to: to.to_owned(),
            verdict,
            at,
            reason,
        });
    }
    Ok(out)
}

fn parse_record_turn(body: &Value) -> Result<RecordTurnInput, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be an object"))?;
    let explicit_id = opt_str(obj, "id")?.map(str::trim).filter(|s| !s.is_empty());
    let obs_id = opt_str(obj, "observation_id")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let id = match (explicit_id, obs_id) {
        (Some(id), Some(obs)) => {
            let derived = turn_id(obs);
            if id != derived && id != obs {
                return Err(Fail::range("id and observation_id must not disagree"));
            }
            id.to_owned()
        }
        (Some(id), None) => id.to_owned(),
        (None, Some(obs)) => turn_id(obs),
        (None, None) => {
            return Err(Fail::range(
                "id or observation_id must be a non-empty string",
            ));
        }
    };
    let session_key = req_non_empty(obj, "session_key")?.to_owned();
    let role = req_non_empty(obj, "role")?.to_owned();
    let text = req_non_empty(obj, "text")?.to_owned();
    let at = opt_str(obj, "at")?.map(str::to_owned);
    Ok(RecordTurnInput {
        id,
        session_key,
        role,
        text,
        at,
    })
}

fn parse_provenance_search(body: &Value) -> Result<ProvenanceSearchRequest, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be an object"))?;
    let query = req_non_empty(obj, "query")?.to_owned();
    let sessions = opt_str_list(obj, "sessions")?;
    let exclude_ids = opt_str_list(obj, "exclude_ids")?.unwrap_or_default();
    let limit = match obj.get("limit") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| Fail::range("limit must be a positive integer"))?;
            let n = usize::try_from(n).unwrap_or(usize::MAX);
            Some(n)
        }
    };
    let as_of = opt_str(obj, "as_of")?.map(str::to_owned);
    Ok(ProvenanceSearchRequest {
        query,
        sessions,
        exclude_ids,
        limit,
        as_of,
    })
}

fn parse_positive_usize_param(raw: Option<&str>, name: &str) -> Result<Option<usize>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let n = raw
        .parse::<usize>()
        .map_err(|_| Fail::range(format!("invalid {name}: {raw}")))?;
    if n == 0 {
        return Err(Fail::range(format!("{name} must be greater than 0")));
    }
    Ok(Some(n))
}

fn parse_bool_param(raw: Option<&str>, name: &str, default: bool) -> Result<bool, Fail> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(Fail::range(format!(
            "invalid {name} {other:?}; expected \"true\" or \"false\""
        ))),
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_, ()>,
) -> Option<Result<Out, Fail>> {
    let graph_name = c.graph.as_str();
    let out = match c.key {
        "GET /v1/graphs/{graph}/aliases" => {
            async {
                let read = c.permit::<Read>()?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let entries = svc.alias_log(read).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "entries": entries,
                })))
            }
            .await
        }
        "POST /v1/graphs/{graph}/aliases" => {
            async {
                let write = c.permit::<Write>()?;
                let entries = parse_alias_entries(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let committed = svc.commit_aliases(write, &entries).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "committed": committed.len(),
                    "entries": committed,
                })))
            }
            .await
        }
        "POST /v1/graphs/{graph}/source-turns" => {
            async {
                let write = c.permit::<Write>()?;
                let input = parse_record_turn(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let outcome = svc.record_source_turn(write, input).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "stored": outcome.stored,
                    "duplicate": outcome.duplicate,
                    "filtered": outcome.filtered,
                    "turn": outcome.turn,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/source-turns" => {
            async {
                let read = c.permit::<Read>()?;
                let mut ids: Vec<String> = Vec::new();
                let mut saw_ids_param = false;
                for (k, v) in c.url.params() {
                    if k == "ids" {
                        saw_ids_param = true;
                        for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            ids.push(part.to_owned());
                        }
                    }
                }
                let session_key = c.url.get("session_key");
                let limit = parse_positive_usize_param(c.url.get("limit"), "limit")?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let ids_filter = (saw_ids_param || !ids.is_empty()).then_some(ids.as_slice());
                let found = svc
                    .list_source_turns(read, ids_filter, session_key, limit)
                    .await
                    .map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "turns": found.turns,
                    "missing": found.missing,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/source-turns/{id}" => {
            async {
                let read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("turn id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let turn = svc
                    .get_source_turn(read, id)
                    .await
                    .map_err(fault)?
                    .ok_or_else(|| Fail::new(404, format!("source turn {id} not found")))?;
                let val = serde_json::to_value(&turn)
                    .map_err(|e| Fail::other(format!("serialize source turn: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "POST /v1/graphs/{graph}/nodes/{id}/recurrence" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let at = match c.body {
                    Value::Null => None,
                    Value::Object(obj) => opt_str(obj, "at")?.map(str::to_owned),
                    _ => return Err(Fail::range("request body must be an object")),
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let res = svc
                    .bump_recurrence(write, id, at.as_deref())
                    .await
                    .map_err(fault)?;
                Ok(Out::Json(res))
            }
            .await
        }
        "POST /v1/graphs/{graph}/corrections/candidates" => {
            async {
                let read = c.permit::<Read>()?;
                let req = parse_provenance_search(c.body)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let res = svc
                    .search_provenance_candidates(read, req)
                    .await
                    .map_err(fault)?;
                let candidates: Vec<Value> = res
                    .candidates
                    .into_iter()
                    .map(|cand| {
                        let id = cand.file.frontmatter.id().unwrap_or_default().to_owned();
                        let fm: Map<String, Value> = cand
                            .file
                            .frontmatter
                            .entries()
                            .map(|(k, v)| (k.to_owned(), v.clone()))
                            .collect();
                        json!({
                            "id": id,
                            "score": cand.score,
                            "locator": cand.file.locator,
                            "content": cand.file.content,
                            "frontmatter": Value::Object(fm),
                        })
                    })
                    .collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), Value::String(graph_name.to_owned()));
                out.insert("degraded".to_owned(), Value::Bool(res.degraded));
                if let Some(reason) = res.degraded_reason {
                    out.insert("degraded_reason".to_owned(), Value::String(reason));
                }
                out.insert("candidates".to_owned(), Value::Array(candidates));
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        "GET /v1/graphs/{graph}/extraction/snapshot" => {
            async {
                let read = c.permit::<Read>()?;
                let include_superseded =
                    parse_bool_param(c.url.get("include_superseded"), "include_superseded", true)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let snap = svc
                    .extraction_snapshot(read, include_superseded)
                    .await
                    .map_err(fault)?;
                let val = serde_json::to_value(&snap)
                    .map_err(|e| Fail::other(format!("serialize extraction snapshot: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
