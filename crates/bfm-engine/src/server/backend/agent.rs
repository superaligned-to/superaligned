use crate::core::access::{Admin, CatalogPermit};
use crate::memory::recall::Surface;
use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::service::config::Entries;
use crate::service::service::{ObserveRequest, Role};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::admin_views::alerts;
use super::agent_conv::{bflag, bnum, braw, bstr, qstr};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

fn need_text(body: &Value, k: &str) -> Result<String, Fail> {
    bstr(body, k).ok_or_else(|| Fail::new(400, format!("{k} must be a string")))
}

pub(super) fn recall_in(body: &Value) -> RecallIn {
    RecallIn {
        workspace: bstr(body, "workspace"),
        prompt: braw(body, "prompt"),
        session_key: braw(body, "sessionKey"),
        semantic_budget_ms: braw(body, "semanticBudgetMs"),
        overrides: RecallOverrides {
            limit: bnum(body, "limit"),
            budget_tokens: bnum(body, "budgetTokens"),
            max_hops: bnum(body, "maxHops"),
            beam_width: bnum(body, "beamWidth"),
            max_nodes: bnum(body, "maxNodes"),
            min_score: bnum(body, "minScore"),
            hop_decay: bnum(body, "hopDecay"),
            mmr_lambda: bnum(body, "mmrLambda"),
            trace: bflag(body, "trace"),
            bind: bflag(body, "bind"),
            include_derived: bflag(body, "includeDerived"),
            include_source: body.get("includeSource").and_then(Value::as_bool),
        },
        as_of: bstr(body, "asOf"),
        surface: surface_of(body),
        with_memories: bflag(body, "withMemories"),
    }
}

fn surface_of(body: &Value) -> Option<Surface> {
    (bstr(body, "surface").as_deref() == Some("hook")).then_some(Surface::Hook)
}

pub fn health_json(
    svc_health: Value,
    eff: &Entries,
    admin: Option<CatalogPermit<'_, Admin>>,
) -> Value {
    let mut out = svc_health;
    if let Some(p) = admin {
        out["alerts"] = alerts(eff, p);
    }
    out
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let url = c.url;
    let body = c.body;
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/turns" => {
            async {
                let p = c.permit()?;
                let role = bstr(body, "role")
                    .and_then(|r| Role::parse(r.as_str()))
                    .filter(|r| matches!(r, Role::User | Role::Assistant))
                    .ok_or_else(|| Fail::new(400, "role must be user or assistant"))?;
                let req = ObserveRequest {
                    workspace: bstr(body, "workspace"),
                    session_key: need_text(body, "sessionKey")?,
                    role,
                    content: need_text(body, "content")?,
                    flush: bflag(body, "flush"),
                    agent: c.agent.cloned(),
                    observed_at: bstr(body, "observedAt"),
                    turn_id: bstr(body, "turnId"),
                };
                let out = svc.observe(p, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(out))
            }
            .await
        }
        "POST /v1/recalls" => {
            async {
                recall(svc, c.permit()?, &recall_in(body))
                    .await
                    .map(|o| Out::Json(o.to_json()))
                    .map_err(|f| fail_of(&f))
            }
            .await
        }
        "POST /v1/recalls/feedback" => {
            async {
                svc.recall_feedback(
                    c.permit()?,
                    body.get("memoryIds").unwrap_or(&Value::Null),
                    body.get("verdict").unwrap_or(&Value::Null),
                    body.get("sessionKey"),
                )
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
            }
            .await
        }
        "GET /v1/health" => Ok(Out::Json(health_json(
            svc.health().await,
            &svc.settings().0,
            c.admin(),
        ))),
        "GET /v1/graph" => {
            async {
                svc.graph_view(
                    c.permit()?,
                    qstr(url, "asOf").as_deref(),
                    url.get("attributes") == Some("true"),
                )
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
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

    fn body(json: &str) -> Value {
        serde_json::from_str::<Value>(json).unwrap_or(Value::Null)
    }

    #[test]
    fn a_plain_recall_request_is_not_a_prompt_time_surface() {
        assert_eq!(recall_in(&body(r#"{"prompt":"a question"}"#)).surface, None);
    }

    #[test]
    fn a_recall_request_opts_into_the_hook_surface_by_name() {
        let r = recall_in(&body(r#"{"prompt":"a question","surface":"hook"}"#));
        assert_eq!(r.surface, Some(Surface::Hook));
    }

    #[test]
    fn an_unknown_surface_name_is_ignored() {
        let r = recall_in(&body(r#"{"prompt":"a question","surface":"aclp"}"#));
        assert_eq!(r.surface, None);
    }
}
