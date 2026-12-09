use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::agent_conv::{bflag, bnum, braw, bstr};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

pub(super) fn recall_in(body: &Value) -> RecallIn {
    RecallIn {
        workspace: bstr(body, "workspace"),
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
            r#"{"prompt":"a question","minRelevance":0.25,"includeArchived":true,"strictWorkspace":false}"#,
        )
        .unwrap_or(Value::Null);
        let parsed = recall_in(&body);
        assert_eq!(parsed.overrides.min_relevance, Some(0.25));
        assert!(parsed.overrides.include_archived);
        assert_eq!(parsed.overrides.strict_workspace, Some(false));
    }
}
