use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::agent_conv::{bflag, bnum, braw, bstr};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

pub(super) fn recall_in(body: &Value) -> RecallIn {
    RecallIn {
        workspace: bstr(body, "workspace"),
        principal: bstr(body, "principal"),
        prompt: braw(body, "prompt"),
        session_key: braw(body, "sessionKey"),
        overrides: RecallOverrides {
            limit: bnum(body, "limit"),
            budget_tokens: bnum(body, "budgetTokens"),
            max_hops: bnum(body, "maxHops"),
            beam_width: bnum(body, "beamWidth"),
            max_nodes: bnum(body, "maxNodes"),
            min_score: bnum(body, "minScore"),
            hop_decay: bnum(body, "hopDecay"),
            mmr_lambda: bnum(body, "mmrLambda"),
            min_relevance: bnum(body, "minRelevance"),
            trace: bflag(body, "trace"),
            include_derived: bflag(body, "includeDerived"),
            include_archived: bflag(body, "includeArchived"),
            include_candidates: bflag(body, "includeCandidates"),
            strict_workspace: body.get("strictWorkspace").and_then(Value::as_bool),
            include_source: body.get("includeSource").and_then(Value::as_bool),
            include_context: body.get("includeContext").and_then(Value::as_bool),
        },
        as_of: bstr(body, "asOf"),
        with_memories: bflag(body, "withMemories"),
    }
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
                recall(svc, c.permit()?, &recall_in(body))
                    .await
                    .map(|o| Out::Json(o.to_json()))
                    .map_err(|f| fail_of(&f))
            }
            .await
        }
        "POST /v1/graphs/{graph}/recalls" => {
            async {
                let permit = c.permit()?;
                let graph_svc = b
                    .graphs
                    .get(c.graph.as_str())
                    .await
                    .map_err(|f| fail_of(&f))?;
                recall(&*graph_svc, permit, &recall_in(body))
                    .await
                    .map(|o| Out::Json(o.to_json()))
                    .map_err(|f| fail_of(&f))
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
                    svc.embeddings()
                        .status_for(target_name, svc.storage())
                        .await
                } else {
                    let g = b.graphs.get(target_name).await.map_err(|f| fail_of(&f))?;
                    g.embeddings().status_for(target_name, g.storage()).await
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
                    let status = svc
                        .embeddings()
                        .status_for(&target_name, svc.storage())
                        .await;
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
                    let status = g.embeddings().status_for(&target_name, g.storage()).await;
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
                let report = if c.graph.as_str() == svc.graph().as_str() {
                    svc.consolidate(write_p, lifecycle_p, opts)
                        .await
                        .map_err(|f| fail_of(&f))?
                } else {
                    let g = b
                        .graphs
                        .get(c.graph.as_str())
                        .await
                        .map_err(|f| fail_of(&f))?;
                    g.consolidate(write_p, lifecycle_p, opts)
                        .await
                        .map_err(|f| fail_of(&f))?
                };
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
        let parsed = recall_in(&body);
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
        assert_eq!(recall_in(&off).overrides.include_context, Some(false));

        let on: Value = serde_json::from_str(r#"{"prompt":"a question","includeContext":true}"#)
            .unwrap_or(Value::Null);
        assert_eq!(recall_in(&on).overrides.include_context, Some(true));
    }

    #[test]
    fn recall_in_reads_min_relevance_include_archived_and_strict_workspace() {
        let body: Value = serde_json::from_str(
            r#"{"prompt":"a question","minRelevance":0.25,"includeArchived":true,"strictWorkspace":false,"principal":"person:alice"}"#,
        )
        .unwrap_or(Value::Null);
        let parsed = recall_in(&body);
        assert_eq!(parsed.overrides.min_relevance, Some(0.25));
        assert!(parsed.overrides.include_archived);
        assert_eq!(parsed.overrides.strict_workspace, Some(false));
        assert_eq!(parsed.principal.as_deref(), Some("person:alice"));
    }
}
