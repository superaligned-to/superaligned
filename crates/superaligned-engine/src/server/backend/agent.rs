use std::collections::BTreeMap;
use std::time::Instant;

use crate::core::telemetry;
use crate::core::telemetry::otlp::{AttrValue, SpanKind};
use crate::memory::service::{RecallIn, RecallOverrides, TaskContextMode, recall};
use crate::store::port::StorageLike;
use serde_json::{Map, Value};

use super::agent_conv::{bflag, bstr};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn opt_str_field(obj: &Map<String, Value>, field: &str) -> Result<Option<String>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Fail::range(format!("{field} must be a string"))),
    }
}

fn opt_bool_field(obj: &Map<String, Value>, field: &str) -> Result<Option<bool>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(Fail::range(format!("{field} must be a boolean"))),
    }
}

fn opt_int_min(obj: &Map<String, Value>, field: &str, min: i64) -> Result<Option<f64>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| Fail::range(format!("{field} must be an integer")))?;
            if n < min {
                return Err(Fail::range(format!(
                    "{field} must be at least {min}, got {n}"
                )));
            }
            Ok(Some(n as f64))
        }
    }
}

fn opt_finite_num(obj: &Map<String, Value>, field: &str) -> Result<Option<f64>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| Fail::range(format!("{field} must be a finite number")))?;
            Ok(Some(n))
        }
    }
}

fn opt_str_list_field(obj: &Map<String, Value>, field: &str) -> Result<Option<Vec<String>>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(Fail::range(format!(
                        "{field} must be an array of non-empty strings"
                    )));
                };
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(Fail::range(format!("{field} must be an array of strings"))),
    }
}

fn opt_str_map_field(
    obj: &Map<String, Value>,
    field: &str,
) -> Result<Option<BTreeMap<String, String>>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let key = k.trim();
                let Some(val) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(Fail::range(format!(
                        "{field} must be an object mapping strings to non-empty strings"
                    )));
                };
                if key.is_empty() {
                    return Err(Fail::range(format!(
                        "{field} keys must be non-empty strings"
                    )));
                }
                out.insert(key.to_owned(), val.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(Fail::range(format!(
            "{field} must be an object mapping strings to strings"
        ))),
    }
}

fn opt_task_context(obj: &Map<String, Value>) -> Result<Option<TaskContextMode>, Fail> {
    match obj.get("taskContext") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.trim() {
            "record" => Ok(Some(TaskContextMode::Record)),
            "use" => Ok(Some(TaskContextMode::Use)),
            "off" => Ok(None),
            other => Err(Fail::range(format!(
                "taskContext must be \"off\", \"record\", or \"use\", got {other:?}"
            ))),
        },
        Some(_) => Err(Fail::range(
            "taskContext must be \"off\", \"record\", or \"use\"",
        )),
    }
}

pub(super) fn recall_in(body: &Value) -> Result<RecallIn, Fail> {
    let obj = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    let session_key = match obj.get("sessionKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(Value::String(s.clone())),
        Some(_) => return Err(Fail::range("sessionKey must be a string")),
    };
    let min_relevance = match opt_finite_num(obj, "minRelevance")? {
        None => None,
        Some(n) if (0.0..=1.0).contains(&n) => Some(n),
        Some(n) => {
            return Err(Fail::range(format!(
                "minRelevance must be between 0 and 1, got {n}"
            )));
        }
    };
    Ok(RecallIn {
        workspace: opt_str_field(obj, "workspace")?,
        principal: opt_str_field(obj, "principal")?,
        agent: opt_str_field(obj, "agent")?,
        prompt: obj.get("prompt").cloned(),
        session_key,
        overrides: RecallOverrides {
            limit: opt_int_min(obj, "limit", 0)?,
            budget_tokens: opt_int_min(obj, "budgetTokens", 1)?,
            max_hops: opt_int_min(obj, "maxHops", 0)?,
            beam_width: opt_int_min(obj, "beamWidth", 0)?,
            max_nodes: opt_int_min(obj, "maxNodes", 1)?,
            min_score: opt_finite_num(obj, "minScore")?,
            hop_decay: opt_finite_num(obj, "hopDecay")?,
            mmr_lambda: opt_finite_num(obj, "mmrLambda")?,
            min_relevance,
            trace: opt_bool_field(obj, "trace")?.unwrap_or(false),
            include_derived: opt_bool_field(obj, "includeDerived")?.unwrap_or(false),
            include_archived: opt_bool_field(obj, "includeArchived")?.unwrap_or(false),
            include_candidates: opt_bool_field(obj, "includeCandidates")?.unwrap_or(false),
            exclude_same_session: opt_bool_field(obj, "excludeSameSession")?.unwrap_or(false),
            strict_workspace: opt_bool_field(obj, "strictWorkspace")?,
            include_source: opt_bool_field(obj, "includeSource")?,
            include_context: opt_bool_field(obj, "includeContext")?,
            include_playbooks: opt_bool_field(obj, "includePlaybooks")?,
            channels: opt_str_list_field(obj, "channels")?,
            context_tags: opt_str_map_field(obj, "contextTags")?,
            task_context: opt_task_context(obj)?,
        },
        as_of: opt_str_field(obj, "asOf")?,
        with_memories: opt_bool_field(obj, "withMemories")?.unwrap_or(false),
    })
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let body = c.body;
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/recalls" => {
            async {
                let req = recall_in(body)?;
                let started = Instant::now();
                let res = telemetry::in_span_with_outcome(
                    "memory.recall",
                    SpanKind::Internal,
                    vec![
                        (
                            "superaligned.graph".to_owned(),
                            AttrValue::Str(svc.graph().as_str().to_owned()),
                        ),
                        (
                            "superaligned.recall.trace".to_owned(),
                            AttrValue::Bool(req.overrides.trace),
                        ),
                    ],
                    |out| {
                        vec![
                            (
                                "superaligned.recall.hits".to_owned(),
                                AttrValue::Int(out.result.included_memories.len() as i64),
                            ),
                            (
                                "superaligned.recall.seeds".to_owned(),
                                AttrValue::Int(out.result.seed_count as i64),
                            ),
                            (
                                "superaligned.recall.expanded".to_owned(),
                                AttrValue::Int(out.result.expanded_count as i64),
                            ),
                            (
                                "superaligned.recall.truncated".to_owned(),
                                AttrValue::Bool(out.result.truncated),
                            ),
                        ]
                    },
                    recall(svc, c.permit()?, &req),
                )
                .await;
                let elapsed = started.elapsed().as_secs_f64();
                match res {
                    Ok(out) => {
                        telemetry::record_recall(
                            "ok",
                            elapsed,
                            Some(out.result.included_memories.len()),
                        );
                        Ok(Out::Json(out.to_json()))
                    }
                    Err(fault) => {
                        telemetry::record_recall("error", elapsed, None);
                        Err(fail_of(&fault))
                    }
                }
            }
            .await
        }
        "POST /v1/graphs/{graph}/recalls" => {
            async {
                let permit = c.permit()?;
                let req = recall_in(body)?;
                let graph_svc = b
                    .graphs
                    .get(c.graph.as_str())
                    .await
                    .map_err(|f| fail_of(&f))?;
                let started = Instant::now();
                let res = telemetry::in_span_with_outcome(
                    "memory.recall",
                    SpanKind::Internal,
                    vec![
                        (
                            "superaligned.graph".to_owned(),
                            AttrValue::Str(c.graph.as_str().to_owned()),
                        ),
                        (
                            "superaligned.recall.trace".to_owned(),
                            AttrValue::Bool(req.overrides.trace),
                        ),
                    ],
                    |out| {
                        vec![
                            (
                                "superaligned.recall.hits".to_owned(),
                                AttrValue::Int(out.result.included_memories.len() as i64),
                            ),
                            (
                                "superaligned.recall.seeds".to_owned(),
                                AttrValue::Int(out.result.seed_count as i64),
                            ),
                            (
                                "superaligned.recall.expanded".to_owned(),
                                AttrValue::Int(out.result.expanded_count as i64),
                            ),
                            (
                                "superaligned.recall.truncated".to_owned(),
                                AttrValue::Bool(out.result.truncated),
                            ),
                        ]
                    },
                    recall(&*graph_svc, permit, &req),
                )
                .await;
                let elapsed = started.elapsed().as_secs_f64();
                match res {
                    Ok(out) => {
                        telemetry::record_recall(
                            "ok",
                            elapsed,
                            Some(out.result.included_memories.len()),
                        );
                        Ok(Out::Json(out.to_json()))
                    }
                    Err(fault) => {
                        telemetry::record_recall("error", elapsed, None);
                        Err(fail_of(&fault))
                    }
                }
            }
            .await
        }
        "GET /v1/health" => Ok(Out::Json(svc.health().await)),
        "GET /v1/internal/embeddings/status" => {
            async {
                let target_name = c
                    .url
                    .get("graph")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(svc.graph().as_str());
                let graph_name = crate::core::access::GraphName::parse(target_name)
                    .ok_or_else(|| Fail::range(format!("Invalid graph name: {target_name}")))?;
                c.access
                    .require(crate::core::access::Scope::Read, &graph_name)?;
                let status = if target_name == svc.graph().as_str() {
                    svc.embeddings().status_for(svc.storage()).await
                } else {
                    let g = b.graphs.get(target_name).await.map_err(|f| fail_of(&f))?;
                    g.embeddings().status_for(g.storage()).await
                };
                let json = serde_json::to_value(&status)
                    .map_err(|e| Fail::other(format!("serialize embeddings status: {e}")))?;
                Ok(Out::Json(json))
            }
            .await
        }
        "POST /v1/internal/embeddings/backfill" => {
            async {
                let target_name =
                    bstr(body, "graph").unwrap_or_else(|| svc.graph().as_str().to_owned());
                let graph_name = crate::core::access::GraphName::parse(&target_name)
                    .ok_or_else(|| Fail::range(format!("Invalid graph name: {target_name}")))?;
                c.access
                    .require(crate::core::access::Scope::Write, &graph_name)?;
                let rebuild = bflag(body, "rebuild");
                if rebuild {
                    c.access
                        .require(crate::core::access::Scope::Erase, &graph_name)?;
                }
                let sync = bflag(body, "sync");
                if target_name == svc.graph().as_str() {
                    if rebuild {
                        svc.embeddings()
                            .clear_graph(&target_name, svc.storage())
                            .await
                            .map_err(|e| Fail::other(e.to_string()))?;
                    }
                    if sync {
                        let _ = svc
                            .embeddings()
                            .backfill_once(
                                &target_name,
                                svc.storage(),
                                crate::service::embeddings::indexer::DEFAULT_BACKFILL_BATCH_SIZE,
                            )
                            .await;
                    }
                    svc.embeddings().notify_work();
                    let status = svc.embeddings().status_for(svc.storage()).await;
                    let json = serde_json::to_value(&status)
                        .map_err(|e| Fail::other(format!("serialize embeddings status: {e}")))?;
                    Ok(Out::Json(json))
                } else {
                    let g = b.graphs.get(&target_name).await.map_err(|f| fail_of(&f))?;
                    if rebuild {
                        g.embeddings()
                            .clear_graph(&target_name, g.storage())
                            .await
                            .map_err(|e| Fail::other(e.to_string()))?;
                    }
                    if sync {
                        let _ = g
                            .embeddings()
                            .backfill_once(
                                &target_name,
                                g.storage(),
                                crate::service::embeddings::indexer::DEFAULT_BACKFILL_BATCH_SIZE,
                            )
                            .await;
                    }
                    g.embeddings().notify_work();
                    let status = g.embeddings().status_for(g.storage()).await;
                    let json = serde_json::to_value(&status)
                        .map_err(|e| Fail::other(format!("serialize embeddings status: {e}")))?;
                    Ok(Out::Json(json))
                }
            }
            .await
        }
        "POST /v1/internal/embeddings/clear" => {
            async {
                let target_name =
                    bstr(body, "graph").unwrap_or_else(|| svc.graph().as_str().to_owned());
                let graph_name = crate::core::access::GraphName::parse(&target_name)
                    .ok_or_else(|| Fail::range(format!("Invalid graph name: {target_name}")))?;
                c.access
                    .require(crate::core::access::Scope::Erase, &graph_name)?;
                let removed = if target_name == svc.graph().as_str() {
                    svc.embeddings()
                        .clear_graph(&target_name, svc.storage())
                        .await
                        .map_err(|e| Fail::other(e.to_string()))?
                } else {
                    let g = b.graphs.get(&target_name).await.map_err(|f| fail_of(&f))?;
                    g.embeddings()
                        .clear_graph(&target_name, g.storage())
                        .await
                        .map_err(|e| Fail::other(e.to_string()))?
                };
                Ok(Out::Json(serde_json::json!({
                    "graph": target_name,
                    "removed": removed,
                })))
            }
            .await
        }
        "POST /v1/internal/graphs/{graph}/consolidate" => {
            async {
                let write_p = c.permit::<crate::core::access::Write>()?;
                let lifecycle_p = c.permit::<crate::core::access::Lifecycle>().ok();
                let dry_run = bflag(body, "dryRun") || bflag(body, "dry_run");
                let limit = body
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(100);
                let opts = crate::service::service::ConsolidateOptions { dry_run, limit };
                let report = telemetry::in_span_with_outcome(
                    "memory.consolidate",
                    SpanKind::Internal,
                    vec![
                        (
                            "superaligned.graph".to_owned(),
                            AttrValue::Str(c.graph.as_str().to_owned()),
                        ),
                        ("superaligned.dry_run".to_owned(), AttrValue::Bool(dry_run)),
                    ],
                    |_| Vec::new(),
                    async {
                        if c.graph.as_str() == svc.graph().as_str() {
                            svc.consolidate(write_p, lifecycle_p, opts)
                                .await
                                .map_err(|f| fail_of(&f))
                        } else {
                            let g = b
                                .graphs
                                .get(c.graph.as_str())
                                .await
                                .map_err(|f| fail_of(&f))?;
                            g.consolidate(write_p, lifecycle_p, opts)
                                .await
                                .map_err(|f| fail_of(&f))
                        }
                    },
                )
                .await?;
                let json = serde_json::to_value(&report)
                    .map_err(|e| Fail::other(format!("serialize consolidate report: {e}")))?;
                Ok(Out::Json(json))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_in_ignores_unknown_fields() {
        let body: Value = serde_json::from_str(
            r#"{"prompt":"a question","abstain":true,"abstainFloor":12,"withMemories":true}"#,
        )
        .unwrap_or(Value::Null);
        let parsed = recall_in(&body).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(parsed.prompt, Some(Value::String("a question".to_owned())));
        assert!(parsed.with_memories);
        assert_eq!(parsed.overrides.include_context, None);
    }

    #[test]
    fn recall_in_reads_include_context_flag() {
        let off: Value = serde_json::from_str(
            r#"{"prompt":"a question","withMemories":true,"includeContext":false}"#,
        )
        .unwrap_or(Value::Null);
        assert_eq!(
            recall_in(&off)
                .unwrap_or_else(|e| panic!("{e:?}"))
                .overrides
                .include_context,
            Some(false)
        );

        let on: Value = serde_json::from_str(r#"{"prompt":"a question","includeContext":true}"#)
            .unwrap_or(Value::Null);
        assert_eq!(
            recall_in(&on)
                .unwrap_or_else(|e| panic!("{e:?}"))
                .overrides
                .include_context,
            Some(true)
        );
    }

    #[test]
    fn recall_in_reads_min_relevance_include_archived_and_strict_workspace() {
        let body: Value = serde_json::from_str(
            r#"{"prompt":"a question","minRelevance":0.25,"includeArchived":true,"strictWorkspace":false,"principal":"person:alice"}"#,
        )
        .unwrap_or(Value::Null);
        let parsed = recall_in(&body).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(parsed.overrides.min_relevance, Some(0.25));
        assert!(parsed.overrides.include_archived);
        assert_eq!(parsed.overrides.strict_workspace, Some(false));
        assert_eq!(parsed.principal.as_deref(), Some("person:alice"));

        let agent_body: Value = serde_json::from_str(
            r#"{"prompt":"deploy","agent":"cursor","includePlaybooks":false,"channels":["style"],"contextTags":{"surface":"ui"}}"#,
        )
        .unwrap_or(Value::Null);
        let parsed_agent = recall_in(&agent_body).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(parsed_agent.agent.as_deref(), Some("cursor"));
        assert_eq!(parsed_agent.overrides.include_playbooks, Some(false));
        assert_eq!(
            parsed_agent.overrides.channels,
            Some(vec!["style".to_owned()])
        );
        assert_eq!(
            parsed_agent
                .overrides
                .context_tags
                .as_ref()
                .and_then(|m| m.get("surface"))
                .map(String::as_str),
            Some("ui")
        );
    }

    #[test]
    fn recall_in_rejects_invalid_types_and_out_of_range_bounds() {
        for bad in [
            serde_json::json!([]),
            serde_json::json!("not an object"),
            serde_json::json!({"prompt": "hi", "minRelevance": -0.1}),
            serde_json::json!({"prompt": "hi", "minRelevance": 1.1}),
            serde_json::json!({"prompt": "hi", "minRelevance": "0.5"}),
            serde_json::json!({"prompt": "hi", "limit": -1}),
            serde_json::json!({"prompt": "hi", "limit": 1.5}),
            serde_json::json!({"prompt": "hi", "limit": "5"}),
            serde_json::json!({"prompt": "hi", "principal": 123}),
            serde_json::json!({"prompt": "hi", "workspace": 123}),
            serde_json::json!({"prompt": "hi", "asOf": 123}),
            serde_json::json!({"prompt": "hi", "sessionKey": 123}),
            serde_json::json!({"prompt": "hi", "strictWorkspace": "false"}),
            serde_json::json!({"prompt": "hi", "includeArchived": "true"}),
            serde_json::json!({"prompt": "hi", "budgetTokens": 0}),
            serde_json::json!({"prompt": "hi", "maxNodes": 0}),
            serde_json::json!({"prompt": "hi", "channels": "style"}),
            serde_json::json!({"prompt": "hi", "channels": [123]}),
            serde_json::json!({"prompt": "hi", "contextTags": ["ui"]}),
            serde_json::json!({"prompt": "hi", "contextTags": {"surface": 42}}),
            serde_json::json!({"prompt": "hi", "taskContext": "invalid"}),
            serde_json::json!({"prompt": "hi", "taskContext": true}),
        ] {
            let err = recall_in(&bad)
                .err()
                .unwrap_or_else(|| panic!("expected range failure for {bad}"));
            assert_eq!(err.status, 400, "{bad}: {err:?}");
        }
        assert!(recall_in(&serde_json::json!({"prompt": "hi", "limit": 0})).is_ok());
        assert!(recall_in(&serde_json::json!({"prompt": "hi", "sessionKey": null})).is_ok());
        assert_eq!(
            recall_in(&serde_json::json!({"prompt": "hi", "taskContext": "record"}))
                .unwrap_or_else(|e| panic!("{e:?}"))
                .overrides
                .task_context,
            Some(TaskContextMode::Record)
        );
        assert_eq!(
            recall_in(&serde_json::json!({"prompt": "hi", "taskContext": "use"}))
                .unwrap_or_else(|e| panic!("{e:?}"))
                .overrides
                .task_context,
            Some(TaskContextMode::Use)
        );
        assert_eq!(
            recall_in(&serde_json::json!({"prompt": "hi", "taskContext": "off"}))
                .unwrap_or_else(|e| panic!("{e:?}"))
                .overrides
                .task_context,
            None
        );
    }
}
