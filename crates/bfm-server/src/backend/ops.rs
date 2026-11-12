use bfm_core::js_json::JsonValue;
use bfm_service::activity::{ActivityRequest, UnlinkedInput};
use bfm_service::service::{
    ConfirmRequest, Diagnosis, IngestLogIn, IngestQueueIn, PurgeRequest, RecallLogIn, StartImport,
    Verdict,
};
use bfm_store::port::StorageLike;

use super::agent::recall_in;
use super::agent_conv::{bflag, bnum, braw, bstr, json_of, list_response, n, obj, qstr, s};
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

fn to_value(v: &JsonValue) -> serde_json::Value {
    serde_json::from_str(&v.to_json_string()).unwrap_or(serde_json::Value::Null)
}

fn q_num(c: &Call<'_>, k: &str) -> Option<f64> {
    c.url
        .get(k)
        .map(|v| JsonValue::String(v.to_owned()).to_number())
}

const HEAVY_RECALL_FIELDS: [&str; 4] = ["context", "seeds", "walk", "scores"];

fn slim_recalls(v: JsonValue) -> JsonValue {
    let JsonValue::Object(fields) = v else {
        return v;
    };
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, val)| match (k.as_str(), val) {
                ("items", JsonValue::Array(items)) => (
                    k,
                    JsonValue::Array(
                        items
                            .into_iter()
                            .map(|item| match item {
                                JsonValue::Object(f) => JsonValue::Object(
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

fn undo_json(o: &bfm_service::correction_apply::CorrectionUndoOutcome) -> JsonValue {
    let mut out = vec![
        ("undone", JsonValue::Bool(o.undone)),
        ("noop", JsonValue::Bool(o.noop)),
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
        out.push(("restored", json_of(r)));
    }
    if o.ledger_dropped {
        out.push(("ledgerDropped", JsonValue::Bool(true)));
    }
    obj(out)
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let p = c.access;
    let body = c.body;
    let url = c.url;
    let null = JsonValue::Null;
    let id = || c.id.map_or(JsonValue::Null, s);
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/ingest-log/health" => svc
            .ingest_health(p, q_num(c, "windowHours"))
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/overview" => svc
            .overview(p)
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/ingest-log" => {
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
            svc.ingest_log(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "POST /v1/ingest" => {
            async {
                let items: Vec<serde_json::Value> = match body.get("items") {
                    Some(JsonValue::Array(list)) => list.iter().map(to_value).collect(),
                    Some(_) => return Err(Fail::new(400, "items must be an array")),
                    None => vec![to_value(body)],
                };
                let out = svc
                    .ingest(p, c.agent, &items)
                    .await
                    .map_err(|f| fail_of(&f))?;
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
            let req = IngestQueueIn {
                status: qstr(url, "status"),
                after: qstr(url, "cursor"),
                limit: q_num(c, "limit"),
            };
            svc.ingest_queue_items(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "GET /v1/ingest-queue/stats" => svc
            .ingest_queue_stats(p)
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/ingest-queue/retry" => svc
            .ingest_queue_retry(p)
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/recalls" => {
            let req = RecallLogIn {
                token_id: None,
                since: qstr(url, "since"),
                until: qstr(url, "until"),
                cursor: qstr(url, "cursor"),
                limit: q_num(c, "limit"),
            };
            let summary = c.url.get("view") == Some("summary");
            svc.recall_log(p, &req)
                .await
                .map(|v| Out::Json(if summary { slim_recalls(v) } else { v }))
                .map_err(|f| fail_of(&f))
        }
        "GET /v1/activity" => {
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
            svc.activity(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "POST /v1/recalls/diagnoses" => {
            async {
                let req = recall_in(body);
                let diag = svc
                    .diagnose_recall(p, body.get("mode"), &req)
                    .await
                    .map_err(|f| fail_of(&f))?;
                let combos = body.get("combinations").unwrap_or(&null);
                match diag {
                    Diagnosis::Explain(v) => Ok(Out::Json(v)),
                    Diagnosis::Delegated {
                        mode: "probe",
                        diagnostic,
                    } => svc
                        .start_probe(&diagnostic, combos)
                        .await
                        .map(Out::Accepted)
                        .map_err(|f| fail_of(&f)),
                    Diagnosis::Delegated { diagnostic, .. } => {
                        let prompt = bstr(body, "prompt").unwrap_or_default();
                        svc.diagnose_sweep(&diagnostic, &prompt, combos)
                            .await
                            .map(Out::Json)
                            .map_err(|f| fail_of(&f))
                    }
                }
            }
            .await
        }
        "GET /v1/recalls/diagnoses/{id}" => svc
            .probe_status(p, &id())
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/imports" => {
            async {
                let req = StartImport {
                    body: body.clone(),
                    agent: c.agent.cloned(),
                };
                let id = svc.start_import(p, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Accepted(obj(vec![("jobId", s(&id))])))
            }
            .await
        }
        "GET /v1/imports/{id}" => svc
            .import_status(p, &id())
            .await
            .map(|job| Out::Json(json_of(&job)))
            .map_err(|f| fail_of(&f)),
        "GET /v1/documents" => match svc.list_documents(p).await {
            Err(f) => Err(fail_of(&f)),
            Ok(docs) => list_response(
                c,
                &docs,
                |d| format!("{}:{}", d.imported_at, d.slug),
                true,
                |page| JsonValue::Array(page.iter().map(json_of).collect()),
            ),
        },
        "POST /v1/memories/confirm" => svc
            .confirm(
                p,
                &ConfirmRequest {
                    ids: braw(body, "ids").unwrap_or(JsonValue::Null),
                },
            )
            .await
            .map(|count| Out::Json(obj(vec![("confirmed", n(count as f64))])))
            .map_err(|f| fail_of(&f)),
        "POST /v1/purges" => svc
            .purge(
                p,
                &PurgeRequest {
                    window_days: bnum(body, "windowDays"),
                    apply: bflag(body, "apply"),
                },
            )
            .await
            .map(|report| Out::Json(json_of(&report)))
            .map_err(|f| fail_of(&f)),
        "POST /v1/corrections/{id}/undo" => svc
            .undo_correction(p, &id())
            .await
            .map(|o| Out::Json(undo_json(&o)))
            .map_err(|f| fail_of(&f)),
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_view_drops_the_heavy_recall_fields() {
        let src = JsonValue::from_json_str(
            r#"{"namespace":"a","items":[{"at":"t","prompt":"p","context":"c","seeds":[1],"walk":[],"scores":{},"selectedIds":["x"]}],"nextCursor":null}"#,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        let out = slim_recalls(src).to_json_string();
        assert_eq!(
            out,
            r#"{"namespace":"a","items":[{"at":"t","prompt":"p","selectedIds":["x"]}],"nextCursor":null}"#
        );
    }
}
