use bfm_memory::service::diagnose_recall;
use bfm_service::fault::Fault;
use bfm_service::service::RecallLogIn;
use bfm_store::port::StorageLike;
use bfm_worker::service::Verdict;
use serde_json::Value;

use super::agent::recall_in;
use super::agent_conv::qstr;
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

fn to_value(v: &Value) -> serde_json::Value {
    serde_json::from_str(&v.to_string()).unwrap_or(serde_json::Value::Null)
}

fn q_num(c: &Call<'_>, k: &str) -> Option<f64> {
    c.url
        .get(k)
        .map(|v| v.trim().parse::<f64>().unwrap_or(f64::NAN))
}

const HEAVY_RECALL_FIELDS: [&str; 4] = ["context", "seeds", "walk", "scores"];

fn slim_recalls(v: Value) -> Value {
    let Value::Object(fields) = v else {
        return v;
    };
    Value::Object(
        fields
            .into_iter()
            .map(|(k, val)| match (k.as_str(), val) {
                ("items", Value::Array(items)) => (
                    k,
                    Value::Array(
                        items
                            .into_iter()
                            .map(|item| match item {
                                Value::Object(f) => Value::Object(
                                    f.into_iter()
                                        .filter(|(name, _)| {
                                            !HEAVY_RECALL_FIELDS.contains(&name.as_str())
                                        })
                                        .collect(),
                                ),
                                other => other,
                            })
                            .collect(),
                    ),
                ),
                (_, val) => (k, val),
            })
            .collect(),
    )
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let body = c.body;
    let url = c.url;
    let fault = |f: Fault| fail_of(&f);
    let out: Result<Out, Fail> = match c.key {
        "POST /v1/ingest" => {
            async {
                let p = c.permit()?;
                let items: Vec<serde_json::Value> = match body.get("items") {
                    Some(Value::Array(list)) => list.iter().map(to_value).collect(),
                    Some(_) => return Err(Fail::new(400, "items must be an array")),
                    None => vec![to_value(body)],
                };
                let out = svc.ingest(p, c.agent, &items).await.map_err(fault)?;
                let rejected = out
                    .results
                    .iter()
                    .filter(|r| r.status == Verdict::Rejected)
                    .count();
                let status = match rejected {
                    0 => 202,
                    n if n == out.results.len() => 422,
                    _ => 207,
                };
                Ok(Out::Coded(status, out.to_json()))
            }
            .await
        }
        "GET /v1/recalls" => {
            async {
                let req = RecallLogIn {
                    token_id: None,
                    since: qstr(url, "since"),
                    until: qstr(url, "until"),
                    cursor: qstr(url, "cursor"),
                    limit: q_num(c, "limit"),
                };
                let summary = c.url.get("view") == Some("summary");
                svc.recall_log(c.permit()?, c.admin(), &req)
                    .await
                    .map(|v| Out::Json(if summary { slim_recalls(v) } else { v }))
                    .map_err(fault)
            }
            .await
        }
        "POST /v1/recalls/diagnoses" => {
            async {
                diagnose_recall(svc, c.permit()?, &recall_in(body))
                    .await
                    .map(Out::Json)
                    .map_err(fault)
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
    fn the_summary_view_drops_the_heavy_recall_fields() {
        let src = serde_json::from_str::<Value>(
            r#"{"namespace":"a","items":[{"at":"t","prompt":"p","context":"c","seeds":[1],"walk":[],"scores":{},"selectedIds":["x"]}],"nextCursor":null}"#,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        let out = slim_recalls(src).to_string();
        assert_eq!(
            out,
            r#"{"namespace":"a","items":[{"at":"t","prompt":"p","selectedIds":["x"]}],"nextCursor":null}"#
        );
    }
}
