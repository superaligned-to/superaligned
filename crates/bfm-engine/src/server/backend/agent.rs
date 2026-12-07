use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::agent_conv::{bflag, bnum, braw, bstr};
use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

pub(super) fn abstain_floor_of(body: &Value) -> Result<Option<f64>, Fail> {
    match body.get("abstainFloor") {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(Some)
            .ok_or_else(|| Fail::range("abstainFloor must be a number greater than or equal to 0")),
    }
}

pub(super) fn recall_in(body: &Value) -> Result<RecallIn, Fail> {
    Ok(RecallIn {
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
            trace: bflag(body, "trace"),
            include_derived: bflag(body, "includeDerived"),
            include_source: body.get("includeSource").and_then(Value::as_bool),
        },
        as_of: bstr(body, "asOf"),
        abstain: bflag(body, "abstain"),
        abstain_floor: abstain_floor_of(body)?,
        with_memories: bflag(body, "withMemories"),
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
                recall(svc, c.permit()?, &recall_in(body)?)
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
                recall(&*graph_svc, permit, &recall_in(body)?)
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

    fn body(json: &str) -> Value {
        serde_json::from_str::<Value>(json).unwrap_or(Value::Null)
    }

    fn parsed(json: &str) -> RecallIn {
        recall_in(&body(json)).unwrap_or_else(|_| RecallIn::new(""))
    }

    #[test]
    fn a_recall_abstains_only_when_asked() {
        assert!(!parsed(r#"{"prompt":"a question"}"#).abstain);
        assert!(parsed(r#"{"prompt":"a question","abstain":true}"#).abstain);
    }

    #[test]
    fn an_abstain_floor_is_carried_only_when_the_body_names_it() {
        assert_eq!(
            parsed(r#"{"prompt":"a question","abstain":true}"#).abstain_floor,
            None
        );
        assert_eq!(
            parsed(r#"{"prompt":"a question","abstain":true,"abstainFloor":null}"#).abstain_floor,
            None
        );
        assert_eq!(
            parsed(r#"{"prompt":"a question","abstain":true,"abstainFloor":12.5}"#).abstain_floor,
            Some(12.5)
        );
        assert_eq!(
            parsed(r#"{"prompt":"a question","abstain":true,"abstainFloor":0}"#).abstain_floor,
            Some(0.0)
        );
    }

    #[test]
    fn an_abstain_floor_that_is_not_a_number_at_or_above_zero_is_refused() {
        for bad in [r#""17""#, "-1", "true", "[]", "{}"] {
            let json = format!(r#"{{"prompt":"a question","abstainFloor":{bad}}}"#);
            let refusal = recall_in(&body(&json)).err().map(|f| (f.status, f.code));
            assert_eq!(refusal, Some((400, "invalid_request")), "{bad}");
        }
    }
}
