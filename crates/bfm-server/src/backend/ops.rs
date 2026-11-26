use bfm_memory::service::diagnose_recall;
use bfm_service::activity::{ActivityRequest, UnlinkedInput};
use bfm_service::fault::Fault;
use bfm_service::service::{ConfirmRequest, IngestLogIn, IngestQueueIn, PurgeRequest, RecallLogIn};
use bfm_store::port::StorageLike;
use bfm_worker::service::{StartImport, Verdict};
use serde_json::Value;

use super::agent::recall_in;
use super::agent_conv::{bflag, bnum, braw, list_response, n, obj, qstr, s};
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};
use bfm_core::json::ser;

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

fn undo_json(o: &bfm_service::correction::apply::CorrectionUndoOutcome) -> Value {
    let mut out = vec![
        ("undone", Value::Bool(o.undone)),
        ("noop", Value::Bool(o.noop)),
    ];
    if let Some(r) = &o.reason {
        out.push(("reason", s(r)));
    }
    if let Some(r) = &o.namespace {
        out.push(("namespace", s(r)));
    }
    if let Some(r) = &o.superseded_id {
        out.push(("supersededId", s(r)));
    }
    if let Some(r) = &o.successor_id {
        out.push(("successorId", s(r)));
    }
    if let Some(r) = &o.restored {
        out.push(("restored", ser(r)));
    }
    if o.ledger_dropped {
        out.push(("ledgerDropped", Value::Bool(true)));
    }
    obj(out)
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let body = c.body;
    let url = c.url;
    let id = || c.id.map_or(Value::Null, s);
    let fault = |f: Fault| fail_of(&f);
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/ingest-log/health" => {
            async {
                svc.ingest_health(c.permit()?, c.admin(), q_num(c, "windowHours"))
                    .await
                    .map(Out::Json)
                    .map_err(fault)
            }
            .await
        }
        "GET /v1/ingest-log" => {
            async {
                let req = IngestLogIn {
                    cursor: qstr(url, "cursor"),
                    stage: qstr(url, "stage"),
                    reason: qstr(url, "reason"),
                    session: qstr(url, "session"),
                    token_id: None,
                    since: qstr(url, "since"),
                    until: qstr(url, "until"),
                    limit: q_num(c, "limit"),
                };
                svc.ingest_log(c.permit()?, c.admin(), &req)
                    .await
                    .map(Out::Json)
                    .map_err(fault)
            }
            .await
        }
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
        "GET /v1/ingest-queue" => {
            async {
                let req = IngestQueueIn {
                    status: qstr(url, "status"),
                    after: qstr(url, "cursor"),
                    limit: q_num(c, "limit"),
                };
                svc.ingest_queue_items(c.permit()?, &req)
                    .await
                    .map(Out::Json)
                    .map_err(fault)
            }
            .await
        }
        "GET /v1/ingest-queue/stats" => {
            async {
                svc.ingest_queue_stats(c.permit()?)
                    .await
                    .map(Out::Json)
                    .map_err(fault)
            }
            .await
        }
        "POST /v1/ingest-queue/retry" => {
            async {
                svc.ingest_queue_retry(c.permit()?)
                    .await
                    .map(Out::Json)
                    .map_err(fault)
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
        "GET /v1/activity" => {
            async {
                let req = ActivityRequest {
                    namespace: None,
                    since: qstr(url, "since"),
                    until: qstr(url, "until"),
                    kind: qstr(url, "kind"),
                    unlinked: qstr(url, "unlinked").map(UnlinkedInput::Text),
                    token_id: None,
                    session: qstr(url, "session"),
                    cursor: qstr(url, "cursor"),
                    limit: q_num(c, "limit"),
                };
                svc.activity(c.permit()?, c.admin(), &req)
                    .await
                    .map(Out::Json)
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
        "POST /v1/imports" => {
            async {
                let req = StartImport {
                    body: body.clone(),
                    agent: c.agent.cloned(),
                };
                let id = svc
                    .start_import(c.permit()?, c.admin(), &req)
                    .await
                    .map_err(fault)?;
                Ok(Out::Accepted(obj(vec![("jobId", s(&id))])))
            }
            .await
        }
        "GET /v1/imports/{id}" => c.permit().and_then(|p| {
            svc.import_status(p, &id())
                .map(|job| Out::Json(ser(&job)))
                .map_err(fault)
        }),
        "GET /v1/documents" => {
            async {
                let docs = svc.list_documents(c.permit()?).await.map_err(fault)?;
                list_response(
                    c,
                    &docs,
                    |d| format!("{}:{}", d.imported_at, d.slug),
                    true,
                    |page| Value::Array(page.iter().map(ser).collect()),
                )
            }
            .await
        }
        "POST /v1/memories/confirm" => {
            async {
                let req = ConfirmRequest {
                    ids: braw(body, "ids").unwrap_or(Value::Null),
                };
                svc.confirm(c.permit()?, &req)
                    .await
                    .map(|count| Out::Json(obj(vec![("confirmed", n(count as f64))])))
                    .map_err(fault)
            }
            .await
        }
        "POST /v1/purges" => {
            async {
                let req = PurgeRequest {
                    window_days: bnum(body, "windowDays"),
                    apply: bflag(body, "apply"),
                    expect: bnum(body, "expect"),
                };
                svc.purge(c.permit()?, &req)
                    .await
                    .map(|report| Out::Json(ser(&report)))
                    .map_err(fault)
            }
            .await
        }
        "POST /v1/corrections/{id}/undo" => {
            async {
                svc.undo_correction(c.permit()?, &id())
                    .await
                    .map(|o| Out::Json(undo_json(&o)))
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
